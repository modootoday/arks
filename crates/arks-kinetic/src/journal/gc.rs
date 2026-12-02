//! Bounded Journal GC, writer-pin root protection, quarantine-and-verify pruning,
//! and stale lock reclamation.

use super::{
    GcJournalReport, Operation, OperationJournal, WriterPinRecord, is_vanishing_entry_error,
};
use crate::atomic::{read_file_if_exists_retrying, remove_file_if_exists};
use crate::error::KineticError;
use crate::format::{
    is_two_hex_dir_name, journal_dir, journal_heads_dir, journal_ops_dir, journal_views_dir,
};
use std::collections::{BTreeSet, BinaryHeap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

impl OperationJournal {
    /// Bounded Journal GC (`arks maintenance gc-journal`): acquires a sibling `gc.lock`
    /// (`O_CREAT | O_EXCL`), ALWAYS retains all active head ops in `heads/` regardless of
    /// wall-clock skew plus all live writer pin roots (`pins/`) plus the newest reachable
    /// committed ops up to `retain_count`, and prunes ONLY ops/views strictly outside the
    /// retained set via clock-independent quarantine-and-verify.
    ///
    /// Existing content-addressed `ops/<op_id>.json` files are NEVER mutated in place;
    /// `op_log()` stops cleanly at pruned parent boundaries.
    pub fn gc_journal(&self, retain_count: usize) -> Result<GcJournalReport, KineticError> {
        let retain_count = retain_count.max(1);
        let jdir = journal_dir(&self.common_dir);
        if !jdir.is_dir() {
            return Ok(GcJournalReport {
                retained_ops: 0,
                pruned_ops: 0,
                pruned_views: 0,
                checkpoint_op_id: None,
            });
        }
        let _lock = GcLockGuard::acquire(&jdir.join("gc.lock"))?;

        // Step 1: Snapshot candidate ops/views BEFORE draining legacy inflight markers
        // and reading live writer pins. Any commit writing brand-new objects after this
        // snapshot produces files outside these sets; content-addressed revivals of old
        // objects are protected by clock-independent quarantine-and-verify below.
        let ops_dir = journal_ops_dir(&self.common_dir);
        let views_dir = journal_views_dir(&self.common_dir);
        let heads_dir = journal_heads_dir(&self.common_dir);
        let candidate_ops = collect_json_stems(&ops_dir)?;
        let candidate_ops_set: BTreeSet<String> =
            candidate_ops.iter().map(|(stem, _)| stem.clone()).collect();
        let candidate_views = collect_json_stems(&views_dir)?;

        // Step 2: Drain legacy `inflight/` markers if present, then inspect all live
        // writer pins in `pins/` BEFORE active heads in `heads/`.
        drain_inflight_commits(&jdir)?;
        let initial_pins = collect_live_pin_roots(&jdir)?;

        let heads = self.head_op_ids()?;
        if heads.is_empty() {
            return Ok(GcJournalReport {
                retained_ops: 0,
                pruned_ops: 0,
                pruned_views: 0,
                checkpoint_op_id: None,
            });
        }

        let mut state = GcKeepState::default();

        // Step 3: Always retain EVERY active head regardless of timestamp skew.
        // Fail closed if any live head file, its operation JSON, or its view is corrupt/missing.
        for head_id in &heads {
            validate_head_file(&heads_dir, head_id)?;
            let op = self.load_op_exact(head_id)?;
            let _ = self.load_view(&op.view_id)?;
            state.kept.insert(op.op_id.clone());
            state.kept_views.insert(op.view_id.clone());
            if state.loaded_op_ids.insert(op.op_id.clone()) {
                self.enqueue_parents(&op.parent_ops, &mut state)?;
                state.kept_ops.push(op);
            }
        }

        // Step 4: Protect EVERY live pin's `parent_ops`, `op_id`, and `view_id`
        // (including pinned parents' views and ancestors via `frontier`).
        state.kept_views.extend(initial_pins.view_ids);
        for pin_op_id in initial_pins.op_ids {
            state.kept.insert(pin_op_id.clone());
            if !state.loaded_op_ids.contains(&pin_op_id) {
                match self.load_op_exact(&pin_op_id) {
                    Ok(op) => {
                        state.kept_views.insert(op.view_id.clone());
                        if state.loaded_op_ids.insert(op.op_id.clone()) {
                            self.enqueue_parents(&op.parent_ops, &mut state)?;
                            state.kept_ops.push(op);
                        }
                    }
                    Err(KineticError::NotFound(_)) => {
                        // In-flight `op_id` pinned before `ops/<op_id>.json` is written.
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        // Step 5: Expand outward from heads and pinned roots preferring newest reachable
        // committed on-disk ops up to `retain_count` (`state.kept_ops.len()` tracks only
        // committed on-disk ops so unwritten in-flight pinned `op_id`s never consume budget).
        while state.kept_ops.len() < retain_count {
            let Some((_, next_id)) = state.frontier.pop() else {
                break;
            };
            if state.loaded_op_ids.contains(&next_id) {
                continue;
            }
            match self.load_op_exact(&next_id) {
                Ok(op) => {
                    state.kept.insert(op.op_id.clone());
                    state.kept_views.insert(op.view_id.clone());
                    if state.loaded_op_ids.insert(op.op_id.clone()) {
                        self.enqueue_parents(&op.parent_ops, &mut state)?;
                        state.kept_ops.push(op);
                    }
                }
                Err(KineticError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }

        // Step 6: Re-scan live pins and live heads immediately before pruning ops so any
        // concurrent `commit_op` starting, stalled, or completing during GC is protected.
        self.absorb_live_heads_and_pins(
            &jdir,
            &heads_dir,
            &candidate_ops_set,
            GcQuarantineTarget::None,
            &mut state,
        )?;

        // Prune ONLY pre-snapshotted ops strictly outside `kept` via clock-independent
        // quarantine-and-verify (never mutate retained op JSONs).
        let mut pruned_ops = 0usize;
        let mut pruned_op_ids: BTreeSet<String> = BTreeSet::new();
        for (stem, path) in candidate_ops {
            if state.kept.contains(&stem) {
                continue;
            }
            let Some(quarantine) = quarantine_for_gc(&ops_dir, &path)? else {
                continue;
            };
            if let Err(err) = self.absorb_live_heads_and_pins(
                &jdir,
                &heads_dir,
                &candidate_ops_set,
                GcQuarantineTarget::Op(&stem),
                &mut state,
            ) {
                let _ = restore_quarantined_file(&quarantine, &path);
                return Err(err);
            }
            if state.kept.contains(&stem) {
                restore_quarantined_file(&quarantine, &path)?;
                if !state.loaded_op_ids.contains(&stem) {
                    if let Ok(op) = self.load_op_exact(&stem) {
                        state.kept_views.insert(op.view_id.clone());
                        if state.loaded_op_ids.insert(op.op_id.clone()) {
                            state.kept_ops.push(op);
                        }
                    }
                }
                continue;
            }
            remove_file_if_exists(&quarantine)?;
            pruned_op_ids.insert(stem);
            pruned_ops += 1;
        }

        // Re-scan live pins and live heads again immediately before pruning views so any
        // concurrent writer reusing a content-addressed view ID stays protected.
        self.absorb_live_heads_and_pins(
            &jdir,
            &heads_dir,
            &candidate_ops_set,
            GcQuarantineTarget::None,
            &mut state,
        )?;

        // Prune ONLY pre-snapshotted views strictly outside `kept_views` via
        // clock-independent quarantine-and-verify.
        let mut pruned_views = 0usize;
        for (stem, path) in candidate_views {
            if state.kept_views.contains(&stem) {
                continue;
            }
            let Some(quarantine) = quarantine_for_gc(&views_dir, &path)? else {
                continue;
            };
            if let Err(err) = self.absorb_live_heads_and_pins(
                &jdir,
                &heads_dir,
                &candidate_ops_set,
                GcQuarantineTarget::View(&stem),
                &mut state,
            ) {
                let _ = restore_quarantined_file(&quarantine, &path);
                return Err(err);
            }
            if state.kept_views.contains(&stem) {
                restore_quarantined_file(&quarantine, &path)?;
                continue;
            }
            remove_file_if_exists(&quarantine)?;
            pruned_views += 1;
        }

        // Report the logical cutoff boundary op without rewriting its immutable JSON.
        let checkpoint_op_id = if pruned_ops > 0 {
            state
                .kept_ops
                .iter()
                .filter(|op| {
                    op.parent_ops
                        .iter()
                        .any(|p| pruned_op_ids.contains(p) || !state.kept.contains(p))
                })
                .min_by(|a, b| {
                    a.timestamp_ms
                        .cmp(&b.timestamp_ms)
                        .then_with(|| a.op_id.cmp(&b.op_id))
                })
                .map(|op| op.op_id.clone())
        } else {
            None
        };

        Ok(GcJournalReport {
            retained_ops: state.kept_ops.len(),
            pruned_ops,
            pruned_views,
            checkpoint_op_id,
        })
    }

    fn enqueue_parents(
        &self,
        parent_ops: &[String],
        state: &mut GcKeepState,
    ) -> Result<(), KineticError> {
        for parent_id in parent_ops {
            if !state.loaded_op_ids.contains(parent_id) && state.queued.insert(parent_id.clone()) {
                match self.load_op_exact(parent_id) {
                    Ok(p_op) => state.frontier.push((p_op.timestamp_ms, p_op.op_id)),
                    Err(KineticError::NotFound(_)) => {
                        // Normal pruned-parent boundary from an earlier GC pass.
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        Ok(())
    }

    fn absorb_post_snapshot_ancestors(
        &self,
        initial_parents: &[String],
        candidate_ops: &BTreeSet<String>,
        quarantined: GcQuarantineTarget<'_>,
        state: &mut GcKeepState,
    ) -> Result<(), KineticError> {
        let mut queue: VecDeque<String> = initial_parents.iter().cloned().collect();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        while let Some(parent_id) = queue.pop_front() {
            if !visited.insert(parent_id.clone())
                || state.loaded_op_ids.contains(&parent_id)
                || candidate_ops.contains(&parent_id)
            {
                continue;
            }
            if matches!(quarantined, GcQuarantineTarget::Op(q) if q == parent_id) {
                state.kept.insert(parent_id);
                continue;
            }
            match self.load_op_exact(&parent_id) {
                Ok(op) => {
                    state.kept.insert(op.op_id.clone());
                    state.kept_views.insert(op.view_id.clone());
                    if state.loaded_op_ids.insert(op.op_id.clone()) {
                        for grand_parent in &op.parent_ops {
                            queue.push_back(grand_parent.clone());
                        }
                        state.kept_ops.push(op);
                    }
                }
                Err(KineticError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    fn absorb_live_heads_and_pins(
        &self,
        jdir: &Path,
        heads_dir: &Path,
        candidate_ops: &BTreeSet<String>,
        quarantined: GcQuarantineTarget<'_>,
        state: &mut GcKeepState,
    ) -> Result<(), KineticError> {
        // Scan `pins/` FIRST and `heads/` SECOND so a writer handing off from an
        // ephemeral pin to a published head cannot slip between the two scans.
        let live_pins = collect_live_pin_roots(jdir)?;
        state.kept_views.extend(live_pins.view_ids);
        for pin_op_id in live_pins.op_ids {
            state.kept.insert(pin_op_id.clone());
            if matches!(quarantined, GcQuarantineTarget::Op(q) if q == pin_op_id) {
                continue;
            }
            if !state.loaded_op_ids.contains(&pin_op_id) {
                match self.load_op_exact(&pin_op_id) {
                    Ok(op) => {
                        state.kept_views.insert(op.view_id.clone());
                        if state.loaded_op_ids.insert(op.op_id.clone()) {
                            let parents = op.parent_ops.clone();
                            state.kept_ops.push(op);
                            self.absorb_post_snapshot_ancestors(
                                &parents,
                                candidate_ops,
                                quarantined,
                                state,
                            )?;
                        }
                    }
                    Err(KineticError::NotFound(_)) => {}
                    Err(err) => return Err(err),
                }
            }
        }

        for live_head in self.head_op_ids()? {
            if matches!(quarantined, GcQuarantineTarget::Op(q) if q == live_head) {
                state.kept.insert(live_head);
                continue;
            }
            if !state.loaded_op_ids.contains(&live_head) {
                validate_head_file(heads_dir, &live_head)?;
                let op = self.load_op_exact(&live_head)?;
                state.kept.insert(op.op_id.clone());
                state.kept_views.insert(op.view_id.clone());
                if !matches!(quarantined, GcQuarantineTarget::View(q) if q == op.view_id) {
                    let _ = self.load_view(&op.view_id)?;
                }
                if state.loaded_op_ids.insert(op.op_id.clone()) {
                    let parents = op.parent_ops.clone();
                    state.kept_ops.push(op);
                    self.absorb_post_snapshot_ancestors(
                        &parents,
                        candidate_ops,
                        quarantined,
                        state,
                    )?;
                }
            }
        }
        Ok(())
    }
}

const STALE_LOCK_SECS: u64 = 30;
const GC_LOCK_MAX_ATTEMPTS: u64 = 500;
static GC_QUARANTINE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
enum GcQuarantineTarget<'a> {
    None,
    Op(&'a str),
    View(&'a str),
}

#[derive(Default)]
struct GcKeepState {
    kept: BTreeSet<String>,
    loaded_op_ids: BTreeSet<String>,
    kept_ops: Vec<Operation>,
    kept_views: BTreeSet<String>,
    frontier: BinaryHeap<(u64, String)>,
    queued: BTreeSet<String>,
}

#[derive(Debug, Default)]
struct LivePinRoots {
    op_ids: BTreeSet<String>,
    view_ids: BTreeSet<String>,
}

fn collect_json_stems(dir: &Path) -> Result<Vec<(String, PathBuf)>, KineticError> {
    let mut out = Vec::new();
    if !dir.is_dir() {
        return Ok(out);
    }
    let read_dir = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(err) => return Err(err.into()),
    };
    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(err) if is_vanishing_entry_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".tmp") {
            continue;
        }
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(err) if is_vanishing_entry_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        if ft.is_dir() && is_two_hex_dir_name(&name) {
            let bucket_rd = match fs::read_dir(entry.path()) {
                Ok(rd) => rd,
                Err(err) if is_vanishing_entry_error(&err) => continue,
                Err(err) => return Err(err.into()),
            };
            for child in bucket_rd {
                let child = match child {
                    Ok(c) => c,
                    Err(err) if is_vanishing_entry_error(&err) => continue,
                    Err(err) => return Err(err.into()),
                };
                let child_name = child.file_name().to_string_lossy().into_owned();
                if child_name.starts_with('.') || child_name.ends_with(".tmp") {
                    continue;
                }
                let child_is_file = match child.file_type() {
                    Ok(cft) => cft.is_file(),
                    Err(err) if is_vanishing_entry_error(&err) => continue,
                    Err(err) => return Err(err.into()),
                };
                if !child_is_file {
                    continue;
                }
                if let Some(rest) = child_name.strip_suffix(".json")
                    && !rest.is_empty()
                {
                    out.push((format!("{name}{rest}"), child.path()));
                }
            }
        } else if ft.is_file()
            && let Some(stem) = name.strip_suffix(".json")
            && !stem.is_empty()
        {
            out.push((stem.to_string(), entry.path()));
        }
    }
    Ok(out)
}

/// Atomically quarantine a GC candidate file to a sibling `.gc.<pid>.<seq>.tmp` path.
///
/// Returns `Ok(Some(quarantine_path))` when moved into quarantine, or `Ok(None)` when
/// the file already vanished (`NotFound`) or is actively locked on Windows
/// (`PermissionDenied` / `ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION`).
pub(super) fn quarantine_for_gc(dir: &Path, path: &Path) -> Result<Option<PathBuf>, KineticError> {
    let seq = GC_QUARANTINE_SEQ.fetch_add(1, Ordering::Relaxed);
    let qdir = path.parent().unwrap_or(dir);
    let quarantine = qdir.join(format!(".gc.{}.{seq}.tmp", std::process::id()));
    match fs::rename(path, &quarantine) {
        Ok(()) => Ok(Some(quarantine)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        #[cfg(windows)]
        Err(err)
            if err.kind() == std::io::ErrorKind::PermissionDenied
                || matches!(err.raw_os_error(), Some(5) | Some(32)) =>
        {
            Ok(None)
        }
        Err(err) => Err(KineticError::Io(format!(
            "quarantine {} -> {}: {err}",
            path.display(),
            quarantine.display()
        ))),
    }
}

/// Restore a quarantined GC file back to its canonical content-addressed path.
///
/// If a concurrent writer already re-materialized identical content at `orig_path`,
/// unlinks the redundant quarantine file and returns `Ok(())`.
pub(super) fn restore_quarantined_file(
    quarantine: &Path,
    orig_path: &Path,
) -> Result<(), KineticError> {
    match fs::rename(quarantine, orig_path) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            if orig_path.is_file() {
                let _ = remove_file_if_exists(quarantine);
                return Ok(());
            }
            #[cfg(windows)]
            let mut last_err = first_err;
            #[cfg(not(windows))]
            let last_err = first_err;
            #[cfg(windows)]
            {
                for attempt in 0..16u64 {
                    std::thread::sleep(std::time::Duration::from_millis(1 + (attempt % 5)));
                    if orig_path.is_file() {
                        let _ = remove_file_if_exists(quarantine);
                        return Ok(());
                    }
                    match fs::rename(quarantine, orig_path) {
                        Ok(()) => return Ok(()),
                        Err(err) => last_err = err,
                    }
                }
            }
            if orig_path.is_file() {
                let _ = remove_file_if_exists(quarantine);
                return Ok(());
            }
            Err(KineticError::Io(format!(
                "restore quarantined {} -> {}: {last_err}",
                quarantine.display(),
                orig_path.display()
            )))
        }
    }
}

fn is_file_stale(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(mtime) = meta.modified() else {
        return false;
    };
    mtime
        .elapsed()
        .map(|d| d.as_secs() >= STALE_LOCK_SECS)
        .unwrap_or(false)
}

/// Safe `#![forbid(unsafe_code)]` PID liveness check for writer pins and GC locks.
///
/// - Current process (`pid == std::process::id()`) is always live.
/// - On Linux with `/proc`, verifies `/proc/<pid>` existence (dead PIDs are reclaimed
///   immediately; live stalled processes are NEVER reclaimed regardless of wall-clock age).
/// - On non-Linux, falls back safely to `!is_file_stale(marker_path)`.
fn is_process_alive(pid: u32, marker_path: &Path) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        if Path::new("/proc").is_dir() {
            return Path::new(&format!("/proc/{pid}")).exists();
        }
    }
    !is_file_stale(marker_path)
}

fn parse_pid_line(content: &str) -> Option<u32> {
    content.lines().find_map(|line| {
        line.trim()
            .strip_prefix("pid=")
            .and_then(|rest| rest.trim().parse::<u32>().ok())
    })
}

fn is_lock_file_reclaimable(path: &Path) -> bool {
    let Some(bytes) = read_file_if_exists_retrying(path).ok().flatten() else {
        return false;
    };
    if let Some(pid) = std::str::from_utf8(&bytes).ok().and_then(parse_pid_line) {
        return !is_process_alive(pid, path);
    }
    is_file_stale(path)
}

fn validate_head_file(heads_dir: &Path, head_id: &str) -> Result<(), KineticError> {
    let head_path = heads_dir.join(head_id);
    match read_file_if_exists_retrying(&head_path)? {
        None => {
            // Head was legitimately superseded by a concurrent `commit_op`;
            // its immutable `ops/<head_id>.json` remains on disk.
            Ok(())
        }
        Some(bytes) => {
            let content = std::str::from_utf8(&bytes).map_err(|err| {
                KineticError::InvalidFormat(format!(
                    "corrupt head file `{}` (invalid UTF-8): {err}",
                    head_path.display()
                ))
            })?;
            if content.trim() != head_id {
                return Err(KineticError::InvalidFormat(format!(
                    "corrupt head file `{}`: content `{}` does not match head id `{head_id}`",
                    head_path.display(),
                    content.trim()
                )));
            }
            Ok(())
        }
    }
}

fn collect_live_pin_roots(jdir: &Path) -> Result<LivePinRoots, KineticError> {
    let pins_dir = jdir.join("pins");
    if !pins_dir.is_dir() {
        return Ok(LivePinRoots::default());
    }
    let mut roots = LivePinRoots::default();
    let read_dir = match fs::read_dir(&pins_dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(roots),
        Err(err) => return Err(err.into()),
    };
    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(err) if is_vanishing_entry_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".tmp") || !name.ends_with(".pin") {
            continue;
        }
        let path = entry.path();
        let Some(bytes) = read_file_if_exists_retrying(&path)? else {
            // Writer finished and dropped its `WriterPinGuard` concurrently.
            continue;
        };
        let record: WriterPinRecord = serde_json::from_slice(&bytes).map_err(|err| {
            KineticError::InvalidFormat(format!("corrupt writer pin `{}`: {err}", path.display()))
        })?;
        if !is_process_alive(record.pid, &path) {
            let _ = remove_file_if_exists(&path);
            continue;
        }
        for parent in record.parent_ops {
            if !parent.is_empty() {
                roots.op_ids.insert(parent);
            }
        }
        if let Some(op_id) = record.op_id.filter(|s| !s.is_empty()) {
            roots.op_ids.insert(op_id);
        }
        if let Some(view_id) = record.view_id.filter(|s| !s.is_empty()) {
            roots.view_ids.insert(view_id);
        }
    }
    Ok(roots)
}

fn drain_inflight_commits(jdir: &Path) -> Result<(), KineticError> {
    let inflight_dir = jdir.join("inflight");
    if !inflight_dir.is_dir() {
        return Ok(());
    }
    let mut tracked: Vec<PathBuf> = Vec::new();
    let read_dir = match fs::read_dir(&inflight_dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(err) if is_vanishing_entry_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".tmp") {
            continue;
        }
        let path = entry.path();
        if is_lock_file_reclaimable(&path) {
            let _ = remove_file_if_exists(&path);
        } else {
            tracked.push(path);
        }
    }
    if tracked.is_empty() {
        return Ok(());
    }
    for _ in 0..250 {
        tracked.retain(|p| p.exists() && !is_lock_file_reclaimable(p));
        if tracked.is_empty() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    Ok(())
}

static GC_RECLAIM_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GC_LOCK_TOKEN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn format_lock_payload(token: u64) -> String {
    format!("pid={}\ntoken={token}\n", std::process::id())
}

/// Atomically create a lock file at `path` pre-populated with `payload` so concurrent
/// observers never see an empty 0-byte lock file. Uses `hard_link` (atomic `O_EXCL` on
/// POSIX and NTFS) with a safe `create_new` fallback on filesystems lacking hard links.
fn try_create_lock_file_atomic(path: &Path, payload: &str) -> std::io::Result<()> {
    let seq = GC_LOCK_TOKEN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("gc.lock");
    let tmp = path.with_file_name(format!(".{fname}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(payload.as_bytes())?;
        f.flush()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = remove_file_if_exists(&tmp);
        return Err(err);
    }
    let link_res = fs::hard_link(&tmp, path);
    let _ = remove_file_if_exists(&tmp);
    match link_res {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::Unsupported => {
            let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
            f.write_all(payload.as_bytes())?;
            f.flush()?;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Quarantine-verify-unlink a stale lock file: renames `path` to a unique sibling `.tmp`,
/// verifies the renamed file's payload is genuinely dead/stale, and restores it if live.
fn quarantine_and_remove_if_reclaimable(path: &Path) -> bool {
    let seq = GC_LOCK_TOKEN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("gc.lock");
    let quarantine = path.with_file_name(format!(".{fname}.dead.{}.{seq}.tmp", std::process::id()));
    if fs::rename(path, &quarantine).is_err() {
        return false;
    }
    if is_lock_file_reclaimable(&quarantine) {
        let _ = remove_file_if_exists(&quarantine);
        true
    } else {
        // Restoring a live lock that raced with our rename preserves mutual exclusion.
        if fs::rename(&quarantine, path).is_err() {
            let _ = remove_file_if_exists(&quarantine);
        }
        false
    }
}

struct ReclaimLockGuard {
    path: PathBuf,
    payload: String,
}

impl Drop for ReclaimLockGuard {
    fn drop(&mut self) {
        if read_file_if_exists_retrying(&self.path)
            .ok()
            .flatten()
            .as_deref()
            == Some(self.payload.as_bytes())
        {
            let _ = remove_file_if_exists(&self.path);
        }
    }
}

/// Serialize stale-lock reclamation both in-process (`GC_RECLAIM_MUTEX`) and across
/// OS processes (`*.reclaim.lock`), holding the reclaim lock across BOTH dead-lock
/// removal AND atomic replacement creation of `gc.lock` so concurrent reclaimers can
/// never steal or delete a live replacement lock.
fn try_reclaim_and_acquire_gc_lock(path: &Path) -> Option<GcLockGuard> {
    let _in_proc = GC_RECLAIM_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !is_lock_file_reclaimable(path) {
        return None;
    }

    let reclaim_path = path.with_extension("reclaim.lock");
    let reclaim_token = GC_LOCK_TOKEN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let reclaim_payload = format_lock_payload(reclaim_token);

    let reclaim_guard = match try_create_lock_file_atomic(&reclaim_path, &reclaim_payload) {
        Ok(()) => ReclaimLockGuard {
            path: reclaim_path,
            payload: reclaim_payload,
        },
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            if is_lock_file_reclaimable(&reclaim_path)
                && quarantine_and_remove_if_reclaimable(&reclaim_path)
                && try_create_lock_file_atomic(&reclaim_path, &reclaim_payload).is_ok()
            {
                ReclaimLockGuard {
                    path: reclaim_path,
                    payload: reclaim_payload,
                }
            } else {
                return None;
            }
        }
        Err(_) => return None,
    };

    if !is_lock_file_reclaimable(path) {
        drop(reclaim_guard);
        return None;
    }
    if !quarantine_and_remove_if_reclaimable(path) {
        drop(reclaim_guard);
        return None;
    }

    let lock_token = GC_LOCK_TOKEN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let lock_payload = format_lock_payload(lock_token);
    let acquired = if try_create_lock_file_atomic(path, &lock_payload).is_ok() {
        Some(GcLockGuard {
            path: path.to_path_buf(),
            payload: lock_payload,
        })
    } else {
        None
    };
    drop(reclaim_guard);
    acquired
}

pub(super) struct GcLockGuard {
    path: PathBuf,
    payload: String,
}

impl GcLockGuard {
    pub(super) fn acquire(path: &Path) -> Result<Self, KineticError> {
        for attempt in 0..GC_LOCK_MAX_ATTEMPTS {
            let token = GC_LOCK_TOKEN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let payload = format_lock_payload(token);
            match try_create_lock_file_atomic(path, &payload) {
                Ok(()) => {
                    return Ok(Self {
                        path: path.to_path_buf(),
                        payload,
                    });
                }
                Err(err)
                    if err.kind() == std::io::ErrorKind::AlreadyExists
                        || (cfg!(windows)
                            && (err.kind() == std::io::ErrorKind::PermissionDenied
                                || matches!(err.raw_os_error(), Some(5) | Some(32)))) =>
                {
                    if err.kind() == std::io::ErrorKind::AlreadyExists
                        && is_lock_file_reclaimable(path)
                    {
                        if let Some(guard) = try_reclaim_and_acquire_gc_lock(path) {
                            return Ok(guard);
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(4 + (attempt % 9)));
                }
                Err(err) => {
                    return Err(KineticError::Io(format!(
                        "acquire gc lock {}: {err}",
                        path.display()
                    )));
                }
            }
        }
        Err(KineticError::Io(format!(
            "timed out acquiring gc lock {}",
            path.display()
        )))
    }
}

impl Drop for GcLockGuard {
    fn drop(&mut self) {
        if read_file_if_exists_retrying(&self.path)
            .ok()
            .flatten()
            .as_deref()
            == Some(self.payload.as_bytes())
        {
            let _ = remove_file_if_exists(&self.path);
        }
    }
}
