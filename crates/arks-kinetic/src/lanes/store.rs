//! On-disk validation, canonical containment, and atomic persistence for
//! `.git/arks/kinetic/lanes/<lane>.json` and lane operation snapshots.

use crate::atomic::{
    read_file_if_exists_retrying, remove_file_if_exists, write_atomic, write_atomic_nosync,
};
use crate::envelope::ChangeUid;
use crate::error::KineticError;
use crate::format::{ensure_kinetic_layout, is_kinetic_enabled, lanes_dir};
use crate::lanes::{LANE_SCHEMA_VERSION, LaneOpSnapshot, LaneRecord};
use arks_oid::Oid;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct HeldLaneLockEntry {
    file: File,
    meta_path: PathBuf,
    depth: usize,
    rank: u8,
    slug: String,
    label: String,
}

thread_local! {
    static HELD_LANE_LOCKS: RefCell<HashMap<PathBuf, HeldLaneLockEntry>> = RefCell::new(HashMap::new());
}

const LANE_LOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// Scope for OS-kernel-backed advisory virtual-lane locks.
///
/// Lock acquisition order when holding multiple locks MUST follow:
/// `Repo` -> `RefTarget` -> `Worktree` -> `Workspace` -> `Bookmarks` -> `Lane`
/// to guarantee deadlock freedom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneLockScope {
    /// Repository-wide fallback scope (`.locks/repo.lock`).
    Repo,
    /// Per-target-ref scope (`.locks/ref-<hash>.lock`) serializing cross-worktree
    /// `swarm integrate --onto <target>` ref reads and updates.
    RefTarget(String),
    /// Per-worktree scope (`.locks/wt-<slug>.lock`) protecting shared `.git/index` and
    /// working-tree re-projection inside one checkout without blocking sibling worktrees.
    Worktree(String),
    /// Per-workspace scope (`.locks/ws-<slug>.lock`) protecting workspace record,
    /// commit chain, and symbolic branch ref updates in `ws exec` and `ws remove`.
    Workspace(String),
    /// Repository-wide bookmark mutation scope (`.locks/bookmarks.lock`).
    Bookmarks,
    /// Per-lane scope (`.locks/lane-<slug>.lock`) protecting a single lane's manifest and
    /// `refs/arks/lanes/<name>` ref updates.
    Lane(String),
}

impl LaneLockScope {
    /// Strict monotonic acquisition rank (`Repo < RefTarget < Worktree < Workspace < Bookmarks < Lane`).
    pub fn rank(&self) -> u8 {
        match self {
            Self::Repo => 0,
            Self::RefTarget(_) => 1,
            Self::Worktree(_) => 2,
            Self::Workspace(_) => 3,
            Self::Bookmarks => 4,
            Self::Lane(_) => 5,
        }
    }

    pub fn slug(&self) -> String {
        match self {
            Self::Repo => "repo".to_string(),
            Self::RefTarget(target) => {
                format!(
                    "ref-{}",
                    &crate::atomic::sha256_hex(target.as_bytes())[..24]
                )
            }
            Self::Worktree(id) => format!("wt-{}", encode_scope_slug(id)),
            Self::Workspace(id) => format!("ws-{}", encode_scope_slug(id)),
            Self::Bookmarks => "bookmarks".to_string(),
            Self::Lane(name) => format!("lane-{}", encode_scope_slug(name)),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Repo => "repo".to_string(),
            Self::RefTarget(target) => format!("ref:{target}"),
            Self::Worktree(id) => format!("worktree:{id}"),
            Self::Workspace(id) => format!("workspace:{id}"),
            Self::Bookmarks => "bookmarks".to_string(),
            Self::Lane(name) => format!("lane:{name}"),
        }
    }
}

/// Return sorted unique lock slugs currently held by this thread.
pub fn active_lock_slugs() -> Vec<String> {
    HELD_LANE_LOCKS.with(|map| {
        let m = map.borrow();
        let slugs: BTreeSet<String> = m.values().map(|e| e.slug.clone()).collect();
        slugs.into_iter().collect()
    })
}

fn rank_from_slug(slug: &str) -> Option<u8> {
    if slug == "repo" {
        Some(0)
    } else if slug.starts_with("ref-") {
        Some(1)
    } else if slug.starts_with("wt-") {
        Some(2)
    } else if slug.starts_with("ws-") {
        Some(3)
    } else if slug == "bookmarks" {
        Some(4)
    } else if slug.starts_with("lane-") {
        Some(5)
    } else {
        None
    }
}

/// Fail fast if `active_csv` (from `ARKS_ACTIVE_LOCKS`) already holds `scope`, `repo`,
/// or a higher `(rank, slug)` lock in the global hierarchy.
pub fn check_active_locks_env(active_csv: &str, scope: &LaneLockScope) -> Result<(), KineticError> {
    let target_slug = scope.slug();
    let target_rank = scope.rank();
    for raw in active_csv.split(',') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        if token == target_slug || token == "repo" {
            return Err(KineticError::InvalidOp(format!(
                "reentrant lock `{}` is already held by ancestor process (`ARKS_ACTIVE_LOCKS`); refusing to deadlock across hook boundary",
                scope.label()
            )));
        }
        if let Some(active_rank) = rank_from_slug(token)
            && (active_rank > target_rank
                || (active_rank == target_rank && token > target_slug.as_str()))
        {
            return Err(KineticError::InvalidOp(format!(
                "cross-process lock order inversion via `ARKS_ACTIVE_LOCKS`: cannot acquire `{}` while ancestor holds `{token}`",
                scope.label()
            )));
        }
    }
    Ok(())
}

fn validate_non_reentrant_lock_order(scope: &LaneLockScope) -> Result<(), KineticError> {
    let target_rank = scope.rank();
    let target_slug = scope.slug();
    HELD_LANE_LOCKS.with(|map| {
        let m = map.borrow();
        if let Some(higher) = m.values().find(|entry| {
            entry.rank > target_rank
                || (entry.rank == target_rank && entry.slug.as_str() > target_slug.as_str())
        }) {
            return Err(KineticError::InvalidOp(format!(
                "lock order inversion: cannot acquire `{}` while holding `{}`",
                scope.label(),
                higher.label
            )));
        }
        Ok(())
    })?;
    if let Ok(active_csv) = std::env::var("ARKS_ACTIVE_LOCKS") {
        check_active_locks_env(&active_csv, scope)?;
    }
    Ok(())
}

fn encode_scope_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' {
            out.push(b as char);
        } else {
            out.push_str(&format!("_{b:02x}"));
        }
    }
    if out.is_empty() {
        "default".to_string()
    } else {
        out
    }
}

/// Reentrant OS advisory lock guard over `.git/arks/kinetic/lanes/.locks/<scope>.lock`.
///
/// Uses Rust 1.89 `std::fs::File::try_lock` (`flock` on Unix / `LockFileEx` on Windows)
/// so the OS kernel releases held locks instantaneously when a process crashes or is killed,
/// eliminating multi-minute stale-lock delays while keeping per-thread reentrancy safe.
#[derive(Debug)]
pub struct LaneLockGuard {
    key: PathBuf,
    released: bool,
}

impl Drop for LaneLockGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        HELD_LANE_LOCKS.with(|map| {
            let mut m = map.borrow_mut();
            let should_remove = match m.get_mut(&self.key) {
                Some(entry) if entry.depth > 1 => {
                    entry.depth -= 1;
                    false
                }
                Some(_) => true,
                None => false,
            };
            if should_remove && let Some(entry) = m.remove(&self.key) {
                let _ = remove_file_if_exists(&entry.meta_path);
                let _ = entry.file.unlock();
                drop(entry.file);
            }
        });
    }
}

/// Lanes lock directory (`.git/arks/kinetic/lanes/.locks/`) holding every
/// `<slug>.lock` and `<slug>.meta`, view locks included.
pub fn lane_locks_dir(common_dir: &Path) -> PathBuf {
    lanes_dir(common_dir).join(".locks")
}

fn compute_lock_paths(common_dir: &Path, scope: &LaneLockScope) -> (PathBuf, PathBuf) {
    let canon_common = fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf());
    let locks_dir = lane_locks_dir(&canon_common);
    let slug = scope.slug();
    (
        locks_dir.join(format!("{slug}.lock")),
        locks_dir.join(format!("{slug}.meta")),
    )
}

fn ensure_locks_dir(lock_path: &Path) -> Result<(), KineticError> {
    if let Some(parent) = lock_path.parent()
        && !parent.is_dir()
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn write_lock_meta(meta_path: &Path, scope: &LaneLockScope, cmd: &str) {
    let pid = std::process::id();
    let ts = crate::atomic::now_ms();
    let body = format!(
        "pid={pid}\nts_ms={ts}\nscope={}\ncmd={cmd}\n",
        scope.label()
    );
    let _ = write_atomic_nosync(meta_path, body.as_bytes());
}

fn format_lock_holder_diag(meta_path: &Path) -> String {
    let Ok(Some(bytes)) = read_file_if_exists_retrying(meta_path) else {
        return "holder=unknown".to_string();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut pid = None;
    let mut ts_ms = None;
    let mut scope = None;
    let mut cmd = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("pid=") {
            pid = Some(v.trim());
        } else if let Some(v) = line.strip_prefix("ts_ms=") {
            ts_ms = v.trim().parse::<u64>().ok();
        } else if let Some(v) = line.strip_prefix("scope=") {
            scope = Some(v.trim());
        } else if let Some(v) = line.strip_prefix("cmd=") {
            cmd = Some(v.trim());
        }
    }
    let age_part = ts_ms
        .map(|ts| format!(", age={}ms", crate::atomic::now_ms().saturating_sub(ts)))
        .unwrap_or_default();
    format!(
        "holder_pid={}{age_part}, scope={}, cmd={}",
        pid.unwrap_or("unknown"),
        scope.unwrap_or("unknown"),
        cmd.unwrap_or("unknown")
    )
}

/// Remove any legacy `create_new` `.lanes.lock` marker left behind by older `arks` versions.
pub fn cleanup_legacy_lane_lock(common_dir: &Path) {
    let legacy = lanes_dir(common_dir).join(".lanes.lock");
    let _ = remove_file_if_exists(&legacy);
}

/// Attempt once (non-blocking) to acquire an OS advisory lock for `scope`.
///
/// Returns `Ok(None)` immediately when another process/thread holds the lock.
pub fn try_acquire_scoped_lane_lock(
    common_dir: &Path,
    scope: &LaneLockScope,
    cmd: &str,
) -> Result<Option<LaneLockGuard>, KineticError> {
    let (lock_path, meta_path) = compute_lock_paths(common_dir, scope);
    let reentered = HELD_LANE_LOCKS.with(|map| {
        let mut m = map.borrow_mut();
        if let Some(entry) = m.get_mut(&lock_path) {
            entry.depth += 1;
            true
        } else {
            false
        }
    });
    if reentered {
        return Ok(Some(LaneLockGuard {
            key: lock_path,
            released: false,
        }));
    }
    validate_non_reentrant_lock_order(scope)?;
    ensure_locks_dir(&lock_path)?;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;

    match file.try_lock() {
        Ok(()) => {
            write_lock_meta(&meta_path, scope, cmd);
            HELD_LANE_LOCKS.with(|map| {
                map.borrow_mut().insert(
                    lock_path.clone(),
                    HeldLaneLockEntry {
                        file,
                        meta_path,
                        depth: 1,
                        rank: scope.rank(),
                        slug: scope.slug(),
                        label: scope.label(),
                    },
                );
            });
            Ok(Some(LaneLockGuard {
                key: lock_path,
                released: false,
            }))
        }
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err.into()),
    }
}

/// Acquire a blocking OS advisory lock for `scope` (bounded by `LANE_LOCK_TIMEOUT`)
/// with diagnostic holder metadata on contention.
pub fn acquire_scoped_lane_lock(
    common_dir: &Path,
    scope: &LaneLockScope,
    cmd: &str,
) -> Result<LaneLockGuard, KineticError> {
    let (lock_path, meta_path) = compute_lock_paths(common_dir, scope);
    let reentered = HELD_LANE_LOCKS.with(|map| {
        let mut m = map.borrow_mut();
        if let Some(entry) = m.get_mut(&lock_path) {
            entry.depth += 1;
            true
        } else {
            false
        }
    });
    if reentered {
        return Ok(LaneLockGuard {
            key: lock_path,
            released: false,
        });
    }
    validate_non_reentrant_lock_order(scope)?;
    ensure_locks_dir(&lock_path)?;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;

    let started = Instant::now();
    let pid = u64::from(std::process::id());
    let mut attempt = 0u64;
    loop {
        match file.try_lock() {
            Ok(()) => {
                write_lock_meta(&meta_path, scope, cmd);
                HELD_LANE_LOCKS.with(|map| {
                    map.borrow_mut().insert(
                        lock_path.clone(),
                        HeldLaneLockEntry {
                            file,
                            meta_path,
                            depth: 1,
                            rank: scope.rank(),
                            slug: scope.slug(),
                            label: scope.label(),
                        },
                    );
                });
                return Ok(LaneLockGuard {
                    key: lock_path,
                    released: false,
                });
            }
            Err(TryLockError::WouldBlock) => {
                if started.elapsed() >= LANE_LOCK_TIMEOUT {
                    let diag = format_lock_holder_diag(&meta_path);
                    return Err(KineticError::Io(format!(
                        "timed out waiting for virtual lane lock `{}` ({diag})",
                        lock_path.display()
                    )));
                }
                attempt = attempt.saturating_add(1);
                let jitter = (attempt.wrapping_mul(17).wrapping_add(pid)) % 30;
                let sleep_ms = (5 + jitter).min(50);
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
    }
}

/// Acquire the per-worktree OS advisory lock protecting shared `.git/index` and
/// working-tree projection inside `worktree_id`.
pub fn acquire_worktree_lock(
    common_dir: &Path,
    worktree_id: &str,
    cmd: &str,
) -> Result<LaneLockGuard, KineticError> {
    acquire_scoped_lane_lock(
        common_dir,
        &LaneLockScope::Worktree(worktree_id.to_string()),
        cmd,
    )
}

/// Acquire the per-target-ref OS advisory lock serializing cross-worktree
/// `swarm integrate --onto <target>` updates.
pub fn acquire_ref_target_lock(
    common_dir: &Path,
    target_ref: &str,
    cmd: &str,
) -> Result<LaneLockGuard, KineticError> {
    acquire_scoped_lane_lock(
        common_dir,
        &LaneLockScope::RefTarget(target_ref.to_string()),
        cmd,
    )
}

/// Acquire the per-workspace OS advisory lock serializing `workspace exec` and
/// `workspace remove` state mutations.
pub fn acquire_workspace_lock(
    common_dir: &Path,
    ws_id: &str,
    cmd: &str,
) -> Result<LaneLockGuard, KineticError> {
    acquire_scoped_lane_lock(
        common_dir,
        &LaneLockScope::Workspace(ws_id.to_string()),
        cmd,
    )
}

/// Acquire the repository-wide bookmark OS advisory lock serializing bookmark mutations.
pub fn acquire_bookmarks_lock(common_dir: &Path, cmd: &str) -> Result<LaneLockGuard, KineticError> {
    acquire_scoped_lane_lock(common_dir, &LaneLockScope::Bookmarks, cmd)
}

/// Try once (non-blocking) to acquire the per-worktree OS advisory lock.
pub fn try_acquire_worktree_lock(
    common_dir: &Path,
    worktree_id: &str,
    cmd: &str,
) -> Result<Option<LaneLockGuard>, KineticError> {
    try_acquire_scoped_lane_lock(
        common_dir,
        &LaneLockScope::Worktree(worktree_id.to_string()),
        cmd,
    )
}

/// Acquire the per-lane OS advisory lock protecting `<lane>.json` and `refs/arks/lanes/<lane>`.
pub fn acquire_lane_scoped_lock(
    common_dir: &Path,
    lane_name: &str,
    cmd: &str,
) -> Result<LaneLockGuard, KineticError> {
    acquire_scoped_lane_lock(common_dir, &LaneLockScope::Lane(lane_name.to_string()), cmd)
}

/// Acquire the repository-scoped virtual-lane mutation lock.
pub fn acquire_lane_lock(common_dir: &Path) -> Result<LaneLockGuard, KineticError> {
    acquire_scoped_lane_lock(common_dir, &LaneLockScope::Repo, "repo")
}

const MAX_LANE_NAME_LEN: usize = 64;

/// Validate a virtual lane identifier per SoT §2.2.
///
/// Enforces:
/// - Length `1..=64` ASCII bytes.
/// - Allowed characters `[A-Za-z0-9._-]`, starting with `[A-Za-z0-9]`.
/// - Rejects `.`, `..`, any `..` substring, `/`, `\`, `:`, `\0`, whitespace,
///   control characters, leading `-`, and trailing `.` or `.lock`.
pub fn validate_lane_name(name: &str) -> Result<(), KineticError> {
    if name.is_empty() || name.len() > MAX_LANE_NAME_LEN {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: length must be 1..={MAX_LANE_NAME_LEN} ASCII bytes"
        )));
    }
    if !name.is_ascii() {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: must be ASCII"
        )));
    }
    if name == "." || name == ".." || name.contains("..") {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: `.` and `..` are forbidden"
        )));
    }
    if name.starts_with('-') {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: leading `-` is forbidden"
        )));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: must start with [A-Za-z0-9]"
        )));
    }
    for &b in bytes {
        if !(b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-') {
            return Err(KineticError::InvalidFormat(format!(
                "invalid lane name `{name}`: disallowed character `{}`",
                b as char
            )));
        }
    }
    if name.ends_with('.') || name.to_ascii_lowercase().ends_with(".lock") {
        return Err(KineticError::InvalidFormat(format!(
            "invalid lane name `{name}`: trailing `.` or `.lock` is forbidden"
        )));
    }
    Ok(())
}

/// Validate and normalize a repo-relative POSIX path without `..`, root prefixes, or NUL bytes.
pub fn validate_repo_rel_path(path: &str) -> Result<String, KineticError> {
    if path.is_empty()
        || path.contains('\0')
        || path.contains('\\')
        || path.contains(':')
        || path.starts_with('/')
        || path.ends_with('/')
        || path.chars().any(char::is_control)
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid repo-relative path `{path}`"
        )));
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(KineticError::InvalidFormat(format!(
                "invalid repo-relative path `{path}`: disallowed segment `{seg}`"
            )));
        }
    }
    Ok(path.to_string())
}

/// Resolve `.git/arks/kinetic/lanes/<lane>.json` with strict name validation
/// and canonical containment inside `lanes_dir(common_dir)`.
pub fn lane_manifest_path(common_dir: &Path, name: &str) -> Result<PathBuf, KineticError> {
    validate_lane_name(name)?;
    let dir = lanes_dir(common_dir);
    let candidate = dir.join(format!("{name}.json"));
    verify_contained_path(&dir, &candidate)?;
    Ok(candidate)
}

fn verify_contained_path(dir: &Path, candidate: &Path) -> Result<(), KineticError> {
    if dir.exists() {
        let dir_meta = fs::symlink_metadata(dir)?;
        if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
            return Err(KineticError::InvalidFormat(format!(
                "lanes directory `{}` must be a real directory",
                dir.display()
            )));
        }
        let canon_dir = fs::canonicalize(dir)?;
        match fs::symlink_metadata(candidate) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(KineticError::InvalidFormat(format!(
                        "lane path `{}` must not be a symlink",
                        candidate.display()
                    )));
                }
                let canon_path = fs::canonicalize(candidate)?;
                if canon_path.parent() != Some(canon_dir.as_path())
                    || !canon_path.starts_with(&canon_dir)
                {
                    return Err(KineticError::InvalidFormat(format!(
                        "lane path `{}` escapes lanes directory `{}`",
                        canon_path.display(),
                        canon_dir.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some(parent) = candidate.parent() else {
                    return Err(KineticError::InvalidFormat(
                        "lane path missing parent directory".into(),
                    ));
                };
                let canon_parent = fs::canonicalize(parent)?;
                if canon_parent != canon_dir {
                    return Err(KineticError::InvalidFormat(format!(
                        "lane path `{}` escapes lanes directory `{}`",
                        candidate.display(),
                        canon_dir.display()
                    )));
                }
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn validate_lane_record(record: &LaneRecord) -> Result<(), KineticError> {
    if record.schema != LANE_SCHEMA_VERSION {
        return Err(KineticError::InvalidFormat(format!(
            "unsupported lane schema version {} (expected {LANE_SCHEMA_VERSION})",
            record.schema
        )));
    }
    validate_lane_name(&record.name)?;
    Oid::from_hex(&record.base_commit_oid).map_err(|err| {
        KineticError::InvalidFormat(format!(
            "invalid lane `{}` base_commit_oid `{}`: {err}",
            record.name, record.base_commit_oid
        ))
    })?;
    Oid::from_hex(&record.head_commit_oid).map_err(|err| {
        KineticError::InvalidFormat(format!(
            "invalid lane `{}` head_commit_oid `{}`: {err}",
            record.name, record.head_commit_oid
        ))
    })?;
    if let Some(ref tree_hex) = record.unapplied_tree_oid {
        Oid::from_hex(tree_hex).map_err(|err| {
            KineticError::InvalidFormat(format!(
                "invalid lane `{}` unapplied_tree_oid `{tree_hex}`: {err}",
                record.name
            ))
        })?;
    }
    ChangeUid::parse_flexible(&record.change_uid).map_err(|err| {
        KineticError::InvalidFormat(format!(
            "invalid lane `{}` change_uid `{}`: {err}",
            record.name, record.change_uid
        ))
    })?;
    for file in &record.owned_files {
        validate_repo_rel_path(file)?;
    }
    for hunk in &record.owned_hunks {
        validate_repo_rel_path(&hunk.path)?;
    }
    Ok(())
}

/// Atomically persist `record` at `.git/arks/kinetic/lanes/<lane>.json`.
pub fn save_lane(common_dir: &Path, record: &LaneRecord) -> Result<(), KineticError> {
    validate_lane_record(record)?;
    if !is_kinetic_enabled(common_dir) || !lanes_dir(common_dir).is_dir() {
        ensure_kinetic_layout(common_dir)?;
    }
    let path = lane_manifest_path(common_dir, &record.name)?;
    let bytes = serde_json::to_vec_pretty(record)?;
    write_atomic(&path, &bytes)
}

/// Load a lane manifest by name without mutating `.git/arks/kinetic/`.
pub fn load_lane(common_dir: &Path, name: &str) -> Result<LaneRecord, KineticError> {
    validate_lane_name(name)?;
    let dir = lanes_dir(common_dir);
    if !dir.is_dir() {
        return Err(KineticError::NotFound(format!("lane `{name}`")));
    }
    let path = lane_manifest_path(common_dir, name)?;
    let Some(bytes) = read_file_if_exists_retrying(&path)? else {
        return Err(KineticError::NotFound(format!("lane `{name}`")));
    };
    let rec: LaneRecord = serde_json::from_slice(&bytes)?;
    if rec.name != name {
        return Err(KineticError::InvalidFormat(format!(
            "corrupt lane manifest `{}`: payload name `{}` does not match `{name}`",
            path.display(),
            rec.name
        )));
    }
    validate_lane_record(&rec)?;
    Ok(rec)
}

/// List all virtual lanes sorted by `name` strictly read-only.
///
/// Returns an empty vector without creating any directories if `lanes/` does not exist.
pub fn list_lanes(common_dir: &Path) -> Result<Vec<LaneRecord>, KineticError> {
    let dir = lanes_dir(common_dir);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if file_name.starts_with('.') || file_name.ends_with(".tmp") {
            continue;
        }
        let ft = entry.file_type()?;
        if !ft.is_file() {
            continue;
        }
        let Some(stem) = file_name.strip_suffix(".json") else {
            continue;
        };
        validate_lane_name(stem)?;
        let Some(bytes) = read_file_if_exists_retrying(&entry.path())? else {
            continue;
        };
        let rec: LaneRecord = serde_json::from_slice(&bytes)?;
        if rec.name != stem {
            return Err(KineticError::InvalidFormat(format!(
                "corrupt lane manifest `{}`: name mismatch `{}`",
                entry.path().display(),
                rec.name
            )));
        }
        validate_lane_record(&rec)?;
        out.push(rec);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Load all lanes into a `BTreeMap<name, LaneRecord>` (read-only).
pub(crate) fn load_lanes_map(
    common_dir: &Path,
) -> Result<BTreeMap<String, LaneRecord>, KineticError> {
    let mut map = BTreeMap::new();
    for lane in list_lanes(common_dir)? {
        map.insert(lane.name.clone(), lane);
    }
    Ok(map)
}

/// Delete a virtual lane manifest file from `.git/arks/kinetic/lanes/`.
pub fn delete_lane(common_dir: &Path, name: &str) -> Result<(), KineticError> {
    let path = lane_manifest_path(common_dir, name)?;
    if !path.is_file() {
        return Err(KineticError::NotFound(format!("lane `{name}`")));
    }
    remove_file_if_exists(&path)?;
    Ok(())
}

fn lane_snapshots_dir(common_dir: &Path) -> PathBuf {
    lanes_dir(common_dir).join("snapshots")
}

fn validate_op_id(op_id: &str) -> Result<&str, KineticError> {
    let norm = op_id.trim();
    if norm.len() < 3
        || !norm
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(KineticError::InvalidOp(format!(
            "invalid lane snapshot op_id `{op_id}`"
        )));
    }
    Ok(norm)
}

/// Persist a pre/post lane operation snapshot keyed by `op_id` under
/// `.git/arks/kinetic/lanes/snapshots/<op_id>.json`.
pub fn save_lane_op_snapshot(
    common_dir: &Path,
    snapshot: &LaneOpSnapshot,
) -> Result<(), KineticError> {
    let id = validate_op_id(&snapshot.op_id)?;
    let dir = lane_snapshots_dir(common_dir);
    if !dir.is_dir() {
        fs::create_dir_all(&dir)?;
    }
    let path = dir.join(format!("{id}.json"));
    verify_contained_path(&dir, &path)?;
    let bytes = serde_json::to_vec_pretty(snapshot)?;
    write_atomic(&path, &bytes)
}

/// Load a persisted lane operation snapshot by `op_id`.
pub fn load_lane_op_snapshot(
    common_dir: &Path,
    op_id: &str,
) -> Result<Option<LaneOpSnapshot>, KineticError> {
    let id = validate_op_id(op_id)?;
    let dir = lane_snapshots_dir(common_dir);
    if !dir.is_dir() {
        return Ok(None);
    }
    let path = dir.join(format!("{id}.json"));
    verify_contained_path(&dir, &path)?;
    let Some(bytes) = read_file_if_exists_retrying(&path)? else {
        return Ok(None);
    };
    let snap: LaneOpSnapshot = serde_json::from_slice(&bytes)?;
    if snap.op_id != id {
        return Err(KineticError::InvalidOp(format!(
            "corrupt lane snapshot `{}`: op_id mismatch `{}`",
            path.display(),
            snap.op_id
        )));
    }
    Ok(Some(snap))
}

/// Replace all `.git/arks/kinetic/lanes/<lane>.json` files on disk to match `target`.
pub(crate) fn restore_lanes_map(
    common_dir: &Path,
    target: &BTreeMap<String, LaneRecord>,
) -> Result<Vec<String>, KineticError> {
    let current = load_lanes_map(common_dir)?;
    for existing_name in current.keys() {
        if !target.contains_key(existing_name) {
            let path = lane_manifest_path(common_dir, existing_name)?;
            remove_file_if_exists(&path)?;
        }
    }
    let mut restored = Vec::with_capacity(target.len());
    for (name, rec) in target {
        save_lane(common_dir, rec)?;
        restored.push(name.clone());
    }
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use tempfile::TempDir;

    #[test]
    fn scoped_lock_order_rejects_inversion() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        ensure_kinetic_layout(common).unwrap();

        let _wt = acquire_worktree_lock(common, "default", "test").unwrap();
        assert!(
            matches!(
                acquire_ref_target_lock(common, "refs/heads/main", "test"),
                Err(KineticError::InvalidOp(msg)) if msg.contains("lock order inversion")
            ),
            "Worktree -> RefTarget must fail fast"
        );
        let _bm = acquire_bookmarks_lock(common, "test").unwrap();
        assert!(
            matches!(
                acquire_workspace_lock(common, "w1", "test"),
                Err(KineticError::InvalidOp(msg)) if msg.contains("lock order inversion")
            ),
            "Bookmarks -> Workspace must fail fast"
        );
        let _lane = acquire_lane_scoped_lock(common, "l1", "test").unwrap();
        drop(_bm);
        assert!(
            matches!(
                acquire_bookmarks_lock(common, "test"),
                Err(KineticError::InvalidOp(msg)) if msg.contains("lock order inversion")
            ),
            "Lane -> Bookmarks must fail fast"
        );
        drop(_wt);
        assert!(
            matches!(
                acquire_worktree_lock(common, "default", "test"),
                Err(KineticError::InvalidOp(msg)) if msg.contains("lock order inversion")
            ),
            "Lane -> Worktree must fail fast"
        );
    }

    #[test]
    fn scoped_lock_ref_target_slug_canonical_and_reentrant() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        ensure_kinetic_layout(common).unwrap();

        let s1 = LaneLockScope::RefTarget("refs/heads/main".into());
        let s2 = LaneLockScope::RefTarget("refs/heads/main".into());
        assert_eq!(s1.slug(), s2.slug());
        assert!(active_lock_slugs().is_empty());

        let g_repo = acquire_scoped_lane_lock(common, &LaneLockScope::Repo, "t1").unwrap();
        let g_ref1 = acquire_ref_target_lock(common, "refs/heads/main", "t1").unwrap();
        let g_ref2 = acquire_ref_target_lock(common, "refs/heads/main", "t2").unwrap();
        let g_wt = acquire_worktree_lock(common, "default", "t1").unwrap();
        let g_ws = acquire_workspace_lock(common, "w1", "t1").unwrap();
        let g_bm = acquire_bookmarks_lock(common, "t1").unwrap();
        let g_lane = acquire_lane_scoped_lock(common, "l1", "t1").unwrap();

        let live = active_lock_slugs();
        assert!(live.contains(&"repo".to_string()));
        assert!(live.contains(&s1.slug()));
        assert!(live.contains(&"wt-default".to_string()));
        assert!(live.contains(&"ws-w1".to_string()));
        assert!(live.contains(&"bookmarks".to_string()));
        assert!(live.contains(&"lane-l1".to_string()));

        drop(g_lane);
        drop(g_bm);
        drop(g_ws);
        drop(g_wt);
        drop(g_ref2);
        assert!(active_lock_slugs().contains(&s1.slug()));
        drop(g_ref1);
        assert!(!active_lock_slugs().contains(&s1.slug()));
        drop(g_repo);
        assert!(active_lock_slugs().is_empty());
    }

    #[test]
    fn check_active_locks_env_enforces_reentrancy_and_cross_process_lock_order() {
        let ws = LaneLockScope::Workspace("w1".into());
        let wt = LaneLockScope::Worktree("default".into());
        assert!(matches!(
            check_active_locks_env("ws-w1,bookmarks", &ws),
            Err(KineticError::InvalidOp(msg)) if msg.contains("ARKS_ACTIVE_LOCKS")
        ));
        assert!(matches!(
            check_active_locks_env("repo", &wt),
            Err(KineticError::InvalidOp(msg)) if msg.contains("ARKS_ACTIVE_LOCKS")
        ));
        assert!(matches!(
            check_active_locks_env("lane-a", &ws),
            Err(KineticError::InvalidOp(msg)) if msg.contains("ARKS_ACTIVE_LOCKS")
        ));
        assert!(matches!(
            check_active_locks_env("ws-w2", &ws),
            Err(KineticError::InvalidOp(msg)) if msg.contains("ARKS_ACTIVE_LOCKS")
        ));
        assert!(check_active_locks_env("ref-deadbeef,wt-default,ws-w0", &ws).is_ok());
    }

    #[test]
    fn intra_thread_same_rank_slug_order_enforced() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        ensure_kinetic_layout(common).unwrap();

        let _la = acquire_lane_scoped_lock(common, "a", "t1").unwrap();
        let _lb = acquire_lane_scoped_lock(common, "b", "t1").unwrap();
        drop(_lb);
        drop(_la);

        let _lb2 = acquire_lane_scoped_lock(common, "b", "t1").unwrap();
        let err = acquire_lane_scoped_lock(common, "a", "t1").unwrap_err();
        assert!(err.to_string().contains("lock order inversion"));
    }

    #[test]
    fn try_acquire_scoped_lane_lock_contends_across_fds() {
        let dir = TempDir::new().unwrap();
        let common = dir.path().to_path_buf();
        ensure_kinetic_layout(&common).unwrap();

        let scope = LaneLockScope::RefTarget("refs/heads/trunk".into());
        let guard = try_acquire_scoped_lane_lock(&common, &scope, "holder")
            .unwrap()
            .expect("initial lock succeeds");

        let (tx, rx) = mpsc::channel();
        let common_c = common.clone();
        let scope_c = scope.clone();
        let h1 = std::thread::spawn(move || {
            let res = try_acquire_scoped_lane_lock(&common_c, &scope_c, "contender").unwrap();
            tx.send(res.is_none()).unwrap();
        });
        assert!(
            rx.recv().unwrap(),
            "second opener must observe WouldBlock / None"
        );
        h1.join().unwrap();

        drop(guard);

        let common_c2 = common;
        let scope_c2 = scope;
        let h2 = std::thread::spawn(move || {
            try_acquire_scoped_lane_lock(&common_c2, &scope_c2, "after-drop")
                .unwrap()
                .is_some()
        });
        assert!(h2.join().unwrap(), "lock must be acquirable after drop");
    }

    #[test]
    fn acquiring_scoped_lock_does_not_enable_kinetic_format_marker() {
        let dir = TempDir::new().unwrap();
        let common = dir.path();
        assert!(!is_kinetic_enabled(common));

        let g_ref = acquire_ref_target_lock(common, "refs/heads/main", "test").unwrap();
        let g_ws = acquire_workspace_lock(common, "w1", "test").unwrap();
        assert!(
            !is_kinetic_enabled(common),
            "acquiring scoped locks must not create or enable .git/arks/kinetic/format"
        );
        drop(g_ws);
        drop(g_ref);
        assert!(!is_kinetic_enabled(common));
    }
}
