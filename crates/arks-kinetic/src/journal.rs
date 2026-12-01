//! `K-Journal`: Lock-Free MVCC Operation DAG, CRDT 3-Way View Convergence,
//! Time-Travel Undo/Revert/Restore, and Bounded Journal Compaction GC.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §5.
//!
//! Lock-free concurrency invariant:
//! - Views (`views/<view_id>.json`) and Operations (`ops/<op_id>.json`) are immutable
//!   and content-addressed by SHA-256.
//! - Committing an operation writes view + op atomically, writes `heads/<op_id>`,
//!   then unlinks replaced `heads/<parent_id>` (ignoring `NotFound`).
//! - Concurrent operations leave sibling files in `heads/`; readers deterministically
//!   converge them via commutative, associative 3-way CRDT view join without data loss.

use crate::atomic::{
    clean_orphan_tmp_files, now_ms, read_file_if_exists_retrying, remove_file_if_exists,
    sha256_hex, write_atomic, write_atomic_nosync, write_content_addressed_sharded,
};
use crate::error::KineticError;
use crate::format::{
    ensure_kinetic_layout, is_two_hex_dir_name, journal_dir, journal_heads_dir, journal_ops_dir,
    journal_views_dir, list_object_files, resolve_object_path,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// State of a Git ref or Kinetic bookmark inside an immutable `RepoView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "targets", rename_all = "lowercase")]
pub enum RefState {
    Resolved(String),
    /// First-class Ref Conflict preserving all divergent targets deterministically.
    Conflicted(Vec<String>),
}

impl RefState {
    pub fn resolved(oid_hex: impl Into<String>) -> Self {
        Self::Resolved(oid_hex.into())
    }

    pub fn is_conflicted(&self) -> bool {
        matches!(self, Self::Conflicted(_))
    }

    pub fn targets(&self) -> Vec<&str> {
        match self {
            Self::Resolved(s) => vec![s.as_str()],
            Self::Conflicted(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

/// Active working-copy pointer for a named workspace inside `RepoView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceView {
    pub workspace_id: String,
    pub commit_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_uid: Option<String>,
}

/// Immutable snapshot of repository state captured at the end of an Operation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_oid: Option<String>,
    #[serde(default)]
    pub refs: BTreeMap<String, RefState>,
    #[serde(default)]
    pub workspaces: BTreeMap<String, WorkspaceView>,
    /// `ChangeUid (base32)` -> sorted unique active commit OIDs (`len > 1` => divergent).
    #[serde(default)]
    pub change_index: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub visible_heads: BTreeSet<String>,
    #[serde(default)]
    pub lease_epoch: u64,
}

impl RepoView {
    /// Register or replace a commit under `change_uid` (removing `replaced_oid` if provided).
    pub fn record_change_commit(
        &mut self,
        change_uid_str: &str,
        new_oid: &str,
        replaced_oid: Option<&str>,
    ) {
        let entry = self
            .change_index
            .entry(change_uid_str.to_string())
            .or_default();
        if let Some(old) = replaced_oid {
            entry.retain(|o| o != old);
            self.visible_heads.remove(old);
        }
        if !entry.iter().any(|o| o == new_oid) {
            entry.push(new_oid.to_string());
            entry.sort();
        }
        self.visible_heads.insert(new_oid.to_string());
    }

    /// Return all `ChangeUid`s that currently have >1 active divergent commit OID.
    pub fn divergent_changes(&self) -> Vec<(&str, &[String])> {
        self.change_index
            .iter()
            .filter(|(_, oids)| oids.len() > 1)
            .map(|(uid, oids)| (uid.as_str(), oids.as_slice()))
            .collect()
    }

    /// Return all refnames currently in a conflicted state.
    pub fn conflicted_refs(&self) -> Vec<(&str, Vec<&str>)> {
        self.refs
            .iter()
            .filter(|(_, state)| state.is_conflicted())
            .map(|(name, state)| (name.as_str(), state.targets()))
            .collect()
    }

    /// Deterministic 3-way CRDT join `side1 + (side2 - base)` over two concurrent views.
    ///
    /// Commutative, associative, idempotent:
    /// - Disjoint ref/workspace/change updates merge cleanly.
    /// - Conflicting ref updates become `RefState::Conflicted(sorted_unique_targets)`.
    /// - Concurrent rewrites of the same `ChangeUid` retain both OIDs as divergent.
    /// - `lease_epoch` takes the monotonic maximum.
    pub fn merge_three_way(base: &Self, side1: &Self, side2: &Self) -> Self {
        let head_ref = merge_opt_field(&base.head_ref, &side1.head_ref, &side2.head_ref);
        let head_oid = merge_opt_field(&base.head_oid, &side1.head_oid, &side2.head_oid);

        // 1. Refs 3-way merge.
        let mut all_ref_names: BTreeSet<&String> = BTreeSet::new();
        all_ref_names.extend(base.refs.keys());
        all_ref_names.extend(side1.refs.keys());
        all_ref_names.extend(side2.refs.keys());
        let mut refs = BTreeMap::new();
        for name in all_ref_names {
            if let Some(merged) = merge_ref_state(
                base.refs.get(name),
                side1.refs.get(name),
                side2.refs.get(name),
            ) {
                refs.insert(name.clone(), merged);
            }
        }

        // 2. Workspaces 3-way merge.
        let mut all_ws: BTreeSet<&String> = BTreeSet::new();
        all_ws.extend(base.workspaces.keys());
        all_ws.extend(side1.workspaces.keys());
        all_ws.extend(side2.workspaces.keys());
        let mut workspaces = BTreeMap::new();
        for ws in all_ws {
            match (
                base.workspaces.get(ws),
                side1.workspaces.get(ws),
                side2.workspaces.get(ws),
            ) {
                (_, Some(a), Some(b)) if a == b => {
                    workspaces.insert(ws.clone(), a.clone());
                }
                (b_opt, Some(a), Some(b)) => {
                    if b_opt == Some(a) {
                        workspaces.insert(ws.clone(), b.clone());
                    } else if b_opt == Some(b) {
                        workspaces.insert(ws.clone(), a.clone());
                    } else {
                        // Deterministic tie-breaker by commit_oid so merge is commutative.
                        let winner = if a.commit_oid >= b.commit_oid { a } else { b };
                        workspaces.insert(ws.clone(), winner.clone());
                    }
                }
                (None, Some(a), None) => {
                    workspaces.insert(ws.clone(), a.clone());
                }
                (None, None, Some(b)) => {
                    workspaces.insert(ws.clone(), b.clone());
                }
                (Some(base_w), Some(a), None) if base_w != a => {
                    workspaces.insert(ws.clone(), a.clone());
                }
                (Some(base_w), None, Some(b)) if base_w != b => {
                    workspaces.insert(ws.clone(), b.clone());
                }
                _ => {}
            }
        }

        // 3. Change index 3-way set merge (preserves divergence cleanly).
        let mut all_uids: BTreeSet<&String> = BTreeSet::new();
        all_uids.extend(base.change_index.keys());
        all_uids.extend(side1.change_index.keys());
        all_uids.extend(side2.change_index.keys());
        let mut change_index = BTreeMap::new();
        for uid in all_uids {
            let b_set: BTreeSet<String> = base
                .change_index
                .get(uid)
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            let s1_set: BTreeSet<String> = side1
                .change_index
                .get(uid)
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            let s2_set: BTreeSet<String> = side2
                .change_index
                .get(uid)
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            let merged_set = merge_sets_three_way(&b_set, &s1_set, &s2_set);
            if !merged_set.is_empty() {
                change_index.insert(uid.clone(), merged_set.into_iter().collect());
            }
        }

        // 4. Visible heads 3-way set merge.
        let mut visible_heads = merge_sets_three_way(
            &base.visible_heads,
            &side1.visible_heads,
            &side2.visible_heads,
        );
        // Guarantee every active workspace commit remains visible.
        for w in workspaces.values() {
            visible_heads.insert(w.commit_oid.clone());
        }

        let lease_epoch = side1.lease_epoch.max(side2.lease_epoch);

        Self {
            head_ref,
            head_oid,
            refs,
            workspaces,
            change_index,
            visible_heads,
            lease_epoch,
        }
    }
}

fn merge_opt_field(
    base: &Option<String>,
    s1: &Option<String>,
    s2: &Option<String>,
) -> Option<String> {
    if s1 == s2 {
        s1.clone()
    } else if s1 == base {
        s2.clone()
    } else if s2 == base {
        s1.clone()
    } else {
        // Commutative deterministic tie-break.
        s1.clone().max(s2.clone())
    }
}

fn merge_ref_state(
    base: Option<&RefState>,
    s1: Option<&RefState>,
    s2: Option<&RefState>,
) -> Option<RefState> {
    if s1 == s2 {
        return s1.cloned();
    }
    if s1 == base {
        return s2.cloned();
    }
    if s2 == base {
        return s1.cloned();
    }
    let mut targets: BTreeSet<String> = BTreeSet::new();
    if let Some(a) = s1 {
        for t in a.targets() {
            targets.insert(t.to_string());
        }
    }
    if let Some(b) = s2 {
        for t in b.targets() {
            targets.insert(t.to_string());
        }
    }
    match targets.len() {
        0 => None,
        1 => targets.into_iter().next().map(RefState::Resolved),
        _ => Some(RefState::Conflicted(targets.into_iter().collect())),
    }
}

fn merge_sets_three_way(
    base: &BTreeSet<String>,
    s1: &BTreeSet<String>,
    s2: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut all = BTreeSet::new();
    all.extend(base.iter().cloned());
    all.extend(s1.iter().cloned());
    all.extend(s2.iter().cloned());
    for item in all {
        let in_b = base.contains(&item);
        let in_1 = s1.contains(&item);
        let in_2 = s2.contains(&item);
        let keep = matches!(
            (in_b, in_1, in_2),
            (false, true, _) | (false, _, true) | (true, true, true)
        );
        if keep {
            out.insert(item);
        }
    }
    out
}

/// Content-addressed payload hashed to derive `Operation::op_id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct OperationBody {
    parent_ops: Vec<String>,
    view_id: String,
    timestamp_ms: u64,
    actor: String,
    workspace_id: String,
    command: Vec<String>,
    description: String,
    #[serde(default)]
    is_checkpoint: bool,
}

/// Immutable Operation node inside `.git/arks/kinetic/journal/ops/<op_id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    pub op_id: String,
    pub parent_ops: Vec<String>,
    pub view_id: String,
    pub timestamp_ms: u64,
    pub actor: String,
    pub workspace_id: String,
    pub command: Vec<String>,
    pub description: String,
    #[serde(default)]
    pub is_checkpoint: bool,
}

/// Preview diff produced before executing `arks undo --preview` / `arks undo -i`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoPreview {
    pub current_op_id: String,
    pub target_op_id: String,
    pub target_description: String,
    pub refs_changed: Vec<(String, Option<RefState>, Option<RefState>)>,
    pub heads_added: Vec<String>,
    pub heads_removed: Vec<String>,
}

/// Summary returned by bounded `gc_journal` compaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcJournalReport {
    pub retained_ops: usize,
    pub pruned_ops: usize,
    pub pruned_views: usize,
    pub checkpoint_op_id: Option<String>,
}

/// Diagnostic report returned by [`OperationJournal::verify_integrity`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalIntegrityReport {
    pub findings: Vec<(String, String)>,
    pub orphan_tmp_files: Vec<String>,
    pub checked_ops: usize,
    pub checked_views: usize,
    pub checked_heads: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WriterPinRecord {
    pid: u32,
    started_ms: u64,
    parent_ops: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    view_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    op_id: Option<String>,
}

/// RAII guard for an active lock-free writer pin under `journal/pins/<pid>-<seq>.pin`.
///
/// While alive, `gc_journal` treats all referenced `parent_ops`, `view_id`, and `op_id`
/// as protected GC roots so concurrent or stalled writers never lose in-flight state.
#[derive(Debug)]
pub struct WriterPinGuard {
    path: PathBuf,
    record: WriterPinRecord,
}

impl WriterPinGuard {
    fn acquire(
        jdir: &Path,
        mut parent_ops: Vec<String>,
        view_id: Option<String>,
        op_id: Option<String>,
    ) -> Result<Self, KineticError> {
        parent_ops.sort();
        parent_ops.dedup();
        let pins_dir = jdir.join("pins");
        if !pins_dir.is_dir() {
            fs::create_dir_all(&pins_dir)?;
        }
        let seq = PIN_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = pins_dir.join(format!("{}-{seq}.pin", std::process::id()));
        let record = WriterPinRecord {
            pid: std::process::id(),
            started_ms: now_ms(),
            parent_ops,
            view_id,
            op_id,
        };
        let guard = Self { path, record };
        guard.persist()?;
        Ok(guard)
    }

    /// Atomically update the pinned `view_id` on disk before writing `views/<view_id>.json`.
    pub fn update_view(&mut self, view_id: impl Into<String>) -> Result<(), KineticError> {
        self.record.view_id = Some(view_id.into());
        self.persist()
    }

    /// Atomically update the pinned `op_id` on disk before writing `ops/<op_id>.json`.
    pub fn update_op(&mut self, op_id: impl Into<String>) -> Result<(), KineticError> {
        self.record.op_id = Some(op_id.into());
        self.persist()
    }

    /// On-disk path of this active writer pin file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn persist(&self) -> Result<(), KineticError> {
        let bytes = serde_json::to_vec(&self.record)?;
        write_atomic_nosync(&self.path, &bytes)
    }
}

impl Drop for WriterPinGuard {
    fn drop(&mut self) {
        let _ = remove_file_if_exists(&self.path);
    }
}

/// Lock-free MVCC Operation Journal rooted at `$GIT_COMMON_DIR/arks/kinetic/journal/`.
#[derive(Debug, Clone)]
pub struct OperationJournal {
    common_dir: PathBuf,
    layout_verified: Arc<AtomicBool>,
}

impl OperationJournal {
    pub fn open(common_dir: impl AsRef<Path>) -> Result<Self, KineticError> {
        let common_dir = common_dir.as_ref().to_path_buf();
        ensure_kinetic_layout(&common_dir)?;
        Ok(Self {
            common_dir,
            layout_verified: Arc::new(AtomicBool::new(true)),
        })
    }

    /// Construct an `OperationJournal` when the caller has already verified the Kinetic layout.
    pub(crate) fn from_verified_layout(common_dir: PathBuf) -> Self {
        Self {
            common_dir,
            layout_verified: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Open an existing `OperationJournal` strictly read-only without creating any directories or files.
    pub fn open_readonly(common_dir: impl AsRef<Path>) -> Result<Self, KineticError> {
        Ok(Self {
            common_dir: common_dir.as_ref().to_path_buf(),
            layout_verified: Arc::new(AtomicBool::new(false)),
        })
    }

    fn ensure_layout_cached(&self) -> Result<(), KineticError> {
        if self.layout_verified.load(Ordering::Acquire) {
            return Ok(());
        }
        ensure_kinetic_layout(&self.common_dir)?;
        self.layout_verified.store(true, Ordering::Release);
        Ok(())
    }

    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    /// List all current lock-free head operation IDs in sorted canonical order.
    pub fn head_op_ids(&self) -> Result<Vec<String>, KineticError> {
        let dir = journal_heads_dir(&self.common_dir);
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut heads = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let Ok(entry) = entry else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.ends_with(".tmp") {
                continue;
            }
            if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                heads.push(name);
            }
        }
        heads.sort();
        Ok(heads)
    }

    /// Read an immutable `Operation` by full ID or unambiguous prefix,
    /// verifying both ID binding and `OperationBody` SHA-256 integrity.
    pub fn load_op(&self, op_id_or_prefix: &str) -> Result<Operation, KineticError> {
        let full = self.resolve_op_id(op_id_or_prefix)?;
        self.load_op_exact(&full)
    }

    fn load_op_exact(&self, full_op_id: &str) -> Result<Operation, KineticError> {
        if full_op_id.is_empty()
            || full_op_id == "."
            || full_op_id.contains('/')
            || full_op_id.contains('\\')
            || full_op_id.contains("..")
            || full_op_id.contains('\0')
            || full_op_id.contains(':')
        {
            return Err(KineticError::InvalidOp(format!(
                "invalid op id `{full_op_id}`"
            )));
        }
        let ops_dir = journal_ops_dir(&self.common_dir);
        let Some(path) = resolve_object_path(&ops_dir, full_op_id, "json") else {
            return Err(KineticError::NotFound(format!("operation `{full_op_id}`")));
        };
        let Some(bytes) = read_file_if_exists_retrying(&path)? else {
            return Err(KineticError::NotFound(format!("operation `{full_op_id}`")));
        };
        let op: Operation = serde_json::from_slice(&bytes)?;
        if op.op_id != full_op_id {
            return Err(KineticError::InvalidOp(format!(
                "corrupt operation `{full_op_id}`: embedded op_id `{}` does not match filename",
                op.op_id
            )));
        }
        let expected = compute_operation_id(&op)?;
        if expected != op.op_id {
            return Err(KineticError::InvalidOp(format!(
                "corrupt operation `{full_op_id}`: body sha256 `{expected}` does not match op_id `{}`",
                op.op_id
            )));
        }
        Ok(op)
    }

    /// Resolve a full op ID or unique hex prefix against `journal/ops/` (probing
    /// `<prefix[..2]>/` sharded buckets plus legacy flat fallback).
    pub fn resolve_op_id(&self, prefix: &str) -> Result<String, KineticError> {
        let norm = prefix.trim().to_ascii_lowercase();
        if norm.is_empty()
            || norm == "."
            || norm.contains('/')
            || norm.contains('\\')
            || norm.contains("..")
            || norm.contains('\0')
            || norm.contains(':')
        {
            return Err(KineticError::InvalidOp(format!("invalid op id `{prefix}`")));
        }
        let ops_dir = journal_ops_dir(&self.common_dir);
        if resolve_object_path(&ops_dir, &norm, "json").is_some_and(|p| p.is_file()) {
            return Ok(norm);
        }
        if !ops_dir.is_dir() {
            return Err(KineticError::NotFound(format!("operation `{prefix}`")));
        }

        let mut matches: BTreeSet<String> = BTreeSet::new();

        // 1. Targeted 2-hex shard bucket probe when prefix has >= 2 ASCII hex chars.
        if norm.is_char_boundary(2) && is_two_hex_dir_name(&norm[..2]) {
            let bucket_name = &norm[..2];
            let rest_prefix = &norm[2..];
            let bucket_dir = ops_dir.join(bucket_name);
            if bucket_dir.is_dir() {
                let rd = match fs::read_dir(&bucket_dir) {
                    Ok(rd) => Some(rd),
                    Err(err) if is_vanishing_entry_error(&err) => None,
                    Err(err) => return Err(err.into()),
                };
                if let Some(rd) = rd {
                    for entry in rd {
                        let entry = match entry {
                            Ok(e) => e,
                            Err(err) if is_vanishing_entry_error(&err) => continue,
                            Err(err) => return Err(err.into()),
                        };
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.starts_with('.') || name.ends_with(".tmp") {
                            continue;
                        }
                        let is_file = match entry.file_type() {
                            Ok(ft) => ft.is_file(),
                            Err(err) if is_vanishing_entry_error(&err) => continue,
                            Err(err) => return Err(err.into()),
                        };
                        if !is_file {
                            continue;
                        }
                        if let Some(rest) = name.strip_suffix(".json")
                            && !rest.is_empty()
                            && rest.starts_with(rest_prefix)
                        {
                            matches.insert(format!("{bucket_name}{rest}"));
                        }
                    }
                }
            }
        }

        // 2. Scan `ops_dir` for legacy flat files (and matching 2-hex buckets when `norm.len() == 1`).
        let root_rd = match fs::read_dir(&ops_dir) {
            Ok(rd) => Some(rd),
            Err(err) if is_vanishing_entry_error(&err) => None,
            Err(err) => return Err(err.into()),
        };
        if let Some(rd) = root_rd {
            for entry in rd {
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
                if ft.is_file() {
                    if let Some(stem) = name.strip_suffix(".json")
                        && stem.starts_with(&norm)
                    {
                        matches.insert(stem.to_string());
                    }
                } else if norm.len() == 1
                    && ft.is_dir()
                    && is_two_hex_dir_name(&name)
                    && name.starts_with(&norm)
                {
                    let bucket_rd = match fs::read_dir(entry.path()) {
                        Ok(brd) => brd,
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
                            matches.insert(format!("{name}{rest}"));
                        }
                    }
                }
            }
        }

        match matches.len() {
            0 => Err(KineticError::NotFound(format!("operation `{prefix}`"))),
            1 => {
                if let Some(only) = matches.into_iter().next() {
                    Ok(only)
                } else {
                    Err(KineticError::NotFound(format!("operation `{prefix}`")))
                }
            }
            n => Err(KineticError::AmbiguousPrefix {
                prefix: prefix.to_string(),
                matches: n,
            }),
        }
    }

    /// Read an immutable `RepoView` by view SHA-256 ID, verifying content digest integrity.
    pub fn load_view(&self, view_id: &str) -> Result<RepoView, KineticError> {
        let norm = view_id.trim().to_ascii_lowercase();
        if norm.is_empty()
            || norm == "."
            || norm.contains('/')
            || norm.contains('\\')
            || norm.contains("..")
            || norm.contains('\0')
            || norm.contains(':')
        {
            return Err(KineticError::InvalidFormat(format!(
                "invalid view id `{view_id}`"
            )));
        }
        let views_dir = journal_views_dir(&self.common_dir);
        let Some(path) = resolve_object_path(&views_dir, &norm, "json") else {
            return Err(KineticError::NotFound(format!("view `{view_id}`")));
        };
        let Some(bytes) = read_file_if_exists_retrying(&path)? else {
            return Err(KineticError::NotFound(format!("view `{view_id}`")));
        };
        let actual = sha256_hex(&bytes);
        if actual != norm {
            return Err(KineticError::InvalidFormat(format!(
                "corrupt view `{norm}`: content sha256 `{actual}` does not match view_id `{norm}`"
            )));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Load the repository view at any historical operation (`--at-op`, pure read-only).
    pub fn load_at_op(&self, op_id_or_prefix: &str) -> Result<(Operation, RepoView), KineticError> {
        let op = self.load_op(op_id_or_prefix)?;
        let view = self.load_view(&op.view_id)?;
        Ok((op, view))
    }

    /// Load the current converged view without mutating on-disk heads.
    ///
    /// If multiple concurrent heads exist, deterministically joins them in memory
    /// via CRDT 3-way view merge.
    pub fn current_view(&self) -> Result<(Vec<String>, RepoView), KineticError> {
        let heads = self.head_op_ids()?;
        if heads.is_empty() {
            return Ok((Vec::new(), RepoView::default()));
        }
        if heads.len() == 1 {
            let (_, view) = self.load_at_op(&heads[0])?;
            return Ok((heads, view));
        }
        let merged = self.merge_head_views(&heads)?;
        Ok((heads, merged))
    }

    /// Publish an active lock-free writer pin under `journal/pins/<pid>-<seq>.pin`.
    ///
    /// Both `commit_op` and integration tests can hold the returned RAII [`WriterPinGuard`]
    /// to protect `parent_ops`, `view_id`, and `op_id` across concurrent `gc_journal` runs.
    pub fn pin_writer(
        &self,
        parent_ops: Vec<String>,
        view_id: Option<String>,
        op_id: Option<String>,
    ) -> Result<WriterPinGuard, KineticError> {
        WriterPinGuard::acquire(&journal_dir(&self.common_dir), parent_ops, view_id, op_id)
    }

    /// Lock-free commit of a new `Operation` + `RepoView` replacing `parent_ops` in `heads/`.
    pub fn commit_op(
        &self,
        parent_ops: Vec<String>,
        view: &RepoView,
        actor: impl Into<String>,
        workspace_id: impl Into<String>,
        command: Vec<String>,
        description: impl Into<String>,
    ) -> Result<Operation, KineticError> {
        self.commit_op_inner(
            parent_ops,
            view,
            actor.into(),
            workspace_id.into(),
            command,
            description.into(),
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_op_inner(
        &self,
        mut parent_ops: Vec<String>,
        view: &RepoView,
        actor: String,
        workspace_id: String,
        command: Vec<String>,
        description: String,
        is_checkpoint: bool,
    ) -> Result<Operation, KineticError> {
        self.ensure_layout_cached()?;

        parent_ops.sort();
        parent_ops.dedup();

        // Compute view & op payloads in memory first so we publish ONE single ephemeral
        // writer pin protecting `parent_ops`, `view_id`, and `op_id` before any disk write.
        let view_bytes = serde_json::to_vec(view)?;
        let view_id = sha256_hex(&view_bytes);

        let body = OperationBody {
            parent_ops: parent_ops.clone(),
            view_id: view_id.clone(),
            timestamp_ms: now_ms(),
            actor: actor.clone(),
            workspace_id: workspace_id.clone(),
            command: command.clone(),
            description: description.clone(),
            is_checkpoint,
        };
        let body_bytes = serde_json::to_vec(&body)?;
        let op_id = sha256_hex(&body_bytes);

        let op = Operation {
            op_id: op_id.clone(),
            parent_ops: parent_ops.clone(),
            view_id: view_id.clone(),
            timestamp_ms: body.timestamp_ms,
            actor,
            workspace_id,
            command,
            description,
            is_checkpoint,
        };
        let op_bytes = serde_json::to_vec(&op)?;

        let jdir = journal_dir(&self.common_dir);
        let pin = WriterPinGuard::acquire(
            &jdir,
            parent_ops.clone(),
            Some(view_id.clone()),
            Some(op_id.clone()),
        )?;

        let views_dir = journal_views_dir(&self.common_dir);
        write_content_addressed_sharded(&views_dir, &view_id, "json", &view_bytes)?;

        let ops_dir = journal_ops_dir(&self.common_dir);
        write_content_addressed_sharded(&ops_dir, &op_id, "json", &op_bytes)?;

        // Publish new head first, then unlink superseded parent heads (lock-free).
        let heads_dir = journal_heads_dir(&self.common_dir);
        write_atomic(&heads_dir.join(&op_id), format!("{op_id}\n").as_bytes())?;
        for parent in &parent_ops {
            if parent != &op_id {
                remove_file_if_exists(&heads_dir.join(parent))?;
            }
        }
        drop(pin);
        Ok(op)
    }

    /// Materialize a CRDT convergence operation whenever >1 concurrent heads exist.
    pub fn converge_heads(
        &self,
        actor: impl Into<String>,
        workspace_id: impl Into<String>,
    ) -> Result<Option<(Operation, RepoView)>, KineticError> {
        let heads = self.head_op_ids()?;
        if heads.len() <= 1 {
            return Ok(None);
        }
        let merged = self.merge_head_views(&heads)?;
        let op = self.commit_op(
            heads.clone(),
            &merged,
            actor,
            workspace_id,
            vec!["arks".into(), "op".into(), "converge".into()],
            format!("converge {} concurrent operations", heads.len()),
        )?;
        Ok(Some((op, merged)))
    }

    fn merge_head_views(&self, heads: &[String]) -> Result<RepoView, KineticError> {
        let mut iter = heads.iter();
        let Some(first_id) = iter.next() else {
            return Ok(RepoView::default());
        };
        let mut acc_id = first_id.clone();
        let mut acc_view = self.load_at_op(first_id)?.1;
        for next_id in iter {
            let next_view = self.load_at_op(next_id)?.1;
            let base_view = match self.find_lca(&acc_id, next_id)? {
                Some(lca_id) => self.load_at_op(&lca_id)?.1,
                None => RepoView::default(),
            };
            acc_view = RepoView::merge_three_way(&base_view, &acc_view, &next_view);
            acc_id = next_id.clone();
        }
        Ok(acc_view)
    }

    fn find_lca(&self, op_a: &str, op_b: &str) -> Result<Option<String>, KineticError> {
        let anc_a = self.ancestors_bfs(op_a)?;
        let mut queue = VecDeque::new();
        let mut visited = BTreeSet::new();
        queue.push_back(op_b.to_string());
        while let Some(cur) = queue.pop_front() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            if anc_a.contains(&cur) {
                return Ok(Some(cur));
            }
            match self.load_op_exact(&cur) {
                Ok(op) => {
                    for p in op.parent_ops {
                        queue.push_back(p);
                    }
                }
                Err(KineticError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(None)
    }

    fn ancestors_bfs(&self, start: &str) -> Result<BTreeSet<String>, KineticError> {
        let mut visited = BTreeSet::new();
        let mut existing = BTreeSet::new();
        let mut queue = VecDeque::new();
        queue.push_back(start.to_string());
        while let Some(cur) = queue.pop_front() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            match self.load_op_exact(&cur) {
                Ok(op) => {
                    existing.insert(cur);
                    for p in op.parent_ops {
                        queue.push_back(p);
                    }
                }
                Err(KineticError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(existing)
    }

    /// Walk the Operation DAG in reverse-chronological order (up to `limit`).
    pub fn op_log(&self, limit: usize) -> Result<Vec<Operation>, KineticError> {
        let heads = self.head_op_ids()?;
        let mut seen = BTreeSet::new();
        let mut queue: VecDeque<String> = heads.into_iter().collect();
        let mut ops = Vec::new();
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            match self.load_op_exact(&id) {
                Ok(op) => {
                    for p in &op.parent_ops {
                        queue.push_back(p.clone());
                    }
                    ops.push(op);
                }
                Err(KineticError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
        ops.sort_by(|a, b| {
            b.timestamp_ms
                .cmp(&a.timestamp_ms)
                .then_with(|| b.op_id.cmp(&a.op_id))
        });
        if limit > 0 && ops.len() > limit {
            ops.truncate(limit);
        }
        Ok(ops)
    }

    /// Compute the target operation `steps` hops back along first-parent chain.
    fn ancestor_by_steps(&self, steps: usize) -> Result<(Vec<String>, Operation), KineticError> {
        if steps == 0 {
            return Err(KineticError::InvalidOp("undo steps must be >= 1".into()));
        }
        let heads = self.head_op_ids()?;
        let Some(tip_id) = heads.last().cloned() else {
            return Err(KineticError::NotFound("operation journal is empty".into()));
        };
        let mut cur = self.load_op(&tip_id)?;
        for _ in 0..steps {
            let Some(parent_id) = cur.parent_ops.first().cloned() else {
                return Err(KineticError::NotFound(format!(
                    "cannot step back {steps} ops: reached root op {}",
                    cur.op_id
                )));
            };
            cur = self.load_op(&parent_id)?;
        }
        Ok((heads, cur))
    }

    /// Preview what `undo(steps)` would change without mutating repository state.
    pub fn preview_undo(&self, steps: usize) -> Result<UndoPreview, KineticError> {
        let (heads, cur_view) = self.current_view()?;
        let current_op_id = heads
            .last()
            .cloned()
            .ok_or_else(|| KineticError::NotFound("operation journal is empty".into()))?;
        let (_, target_op) = self.ancestor_by_steps(steps)?;
        let target_view = self.load_view(&target_op.view_id)?;

        let mut refs_changed = Vec::new();
        let mut all_refs: BTreeSet<&String> = BTreeSet::new();
        all_refs.extend(cur_view.refs.keys());
        all_refs.extend(target_view.refs.keys());
        for name in all_refs {
            let before = cur_view.refs.get(name).cloned();
            let after = target_view.refs.get(name).cloned();
            if before != after {
                refs_changed.push((name.clone(), before, after));
            }
        }
        let heads_added: Vec<String> = target_view
            .visible_heads
            .difference(&cur_view.visible_heads)
            .cloned()
            .collect();
        let heads_removed: Vec<String> = cur_view
            .visible_heads
            .difference(&target_view.visible_heads)
            .cloned()
            .collect();

        Ok(UndoPreview {
            current_op_id,
            target_op_id: target_op.op_id,
            target_description: target_op.description,
            refs_changed,
            heads_added,
            heads_removed,
        })
    }

    /// Undo `steps` operations by appending a new operation restoring that view.
    pub fn undo(
        &self,
        steps: usize,
        actor: impl Into<String>,
        workspace_id: impl Into<String>,
    ) -> Result<(Operation, RepoView), KineticError> {
        let (heads, target_op) = self.ancestor_by_steps(steps)?;
        let target_view = self.load_view(&target_op.view_id)?;
        let op = self.commit_op(
            heads,
            &target_view,
            actor,
            workspace_id,
            vec!["arks".into(), "undo".into(), steps.to_string()],
            format!(
                "undo {steps} op(s) -> {}",
                &target_op.op_id[..12.min(target_op.op_id.len())]
            ),
        )?;
        Ok((op, target_view))
    }

    /// Restore the repository view to an explicit historical operation (`arks op restore`).
    pub fn restore_op(
        &self,
        target_op_prefix: &str,
        actor: impl Into<String>,
        workspace_id: impl Into<String>,
    ) -> Result<(Operation, RepoView), KineticError> {
        let heads = self.head_op_ids()?;
        let (target_op, target_view) = self.load_at_op(target_op_prefix)?;
        let op = self.commit_op(
            heads,
            &target_view,
            actor,
            workspace_id,
            vec![
                "arks".into(),
                "op".into(),
                "restore".into(),
                target_op.op_id.clone(),
            ],
            format!(
                "restore op {}",
                &target_op.op_id[..12.min(target_op.op_id.len())]
            ),
        )?;
        Ok((op, target_view))
    }

    /// Revert a specific historical operation (even non-tip) via inverse 3-way view merge:
    /// `current_view + (parent_of_target_view - target_view)`.
    pub fn revert_op(
        &self,
        target_op_prefix: &str,
        actor: impl Into<String>,
        workspace_id: impl Into<String>,
    ) -> Result<(Operation, RepoView), KineticError> {
        let (heads, cur_view) = self.current_view()?;
        let (target_op, target_view) = self.load_at_op(target_op_prefix)?;
        let parent_view = match target_op.parent_ops.first() {
            Some(pid) => self.load_at_op(pid)?.1,
            None => RepoView::default(),
        };
        let reverted_view = RepoView::merge_three_way(&target_view, &cur_view, &parent_view);
        let op = self.commit_op(
            heads,
            &reverted_view,
            actor,
            workspace_id,
            vec![
                "arks".into(),
                "op".into(),
                "revert".into(),
                target_op.op_id.clone(),
            ],
            format!(
                "revert op {}",
                &target_op.op_id[..12.min(target_op.op_id.len())]
            ),
        )?;
        Ok((op, reverted_view))
    }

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

    /// Audit `heads/`, `ops/`, `views/`, `pins/`, and `inflight/` for corruption,
    /// broken links, content-hash mismatches, and orphaned `.tmp` artifacts without
    /// mutating any files or panicking on corrupt payloads.
    pub fn verify_integrity(&self) -> Result<JournalIntegrityReport, KineticError> {
        let mut report = JournalIntegrityReport::default();
        let jdir = journal_dir(&self.common_dir);
        if !jdir.is_dir() {
            return Ok(report);
        }

        // 1. Scan all journal subdirectories (including 2-hex buckets under `ops/` & `views/`)
        // for orphaned `.tmp` files.
        for sub in JOURNAL_SUBDIRS {
            let dir = jdir.join(sub);
            if !dir.is_dir() {
                continue;
            }
            let allow_two_hex = matches!(sub, "ops" | "views");
            for (name, path, is_file, is_dir) in sorted_dir_entries(&dir)? {
                if name.ends_with(".tmp") && is_file {
                    report.orphan_tmp_files.push(path.display().to_string());
                } else if allow_two_hex && is_dir && is_two_hex_dir_name(&name) {
                    for (child_name, child_path, child_is_file, _) in sorted_dir_entries(&path)? {
                        if child_name.ends_with(".tmp") && child_is_file {
                            report
                                .orphan_tmp_files
                                .push(child_path.display().to_string());
                        }
                    }
                }
            }
        }
        report.orphan_tmp_files.sort();

        // 2. Verify every head file in `heads/`.
        let heads_dir = journal_heads_dir(&self.common_dir);
        let ops_dir = journal_ops_dir(&self.common_dir);
        let views_dir = journal_views_dir(&self.common_dir);
        if heads_dir.is_dir() {
            for (name, path, is_file, _) in sorted_dir_entries(&heads_dir)? {
                if name.ends_with(".tmp") || name.starts_with('.') {
                    continue;
                }
                let path_str = path.display().to_string();
                if !is_file {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-file entry `{name}` in heads/"),
                    ));
                    continue;
                }
                report.checked_heads += 1;
                match read_file_if_exists_retrying(&path) {
                    Ok(Some(bytes)) => match std::str::from_utf8(&bytes) {
                        Ok(contents) => {
                            if contents.trim() != name {
                                report.findings.push((
                                    path_str.clone(),
                                    format!(
                                        "head file content `{}` does not match filename `{name}`",
                                        contents.trim()
                                    ),
                                ));
                            }
                        }
                        Err(err) => {
                            report.findings.push((
                                path_str.clone(),
                                format!("corrupt head file (invalid UTF-8): {err}"),
                            ));
                        }
                    },
                    Ok(None) => {
                        report.checked_heads = report.checked_heads.saturating_sub(1);
                        continue;
                    }
                    Err(err) => {
                        report
                            .findings
                            .push((path_str.clone(), format!("unreadable head file: {err}")));
                    }
                }
                if !resolve_object_path(&ops_dir, &name, "json").is_some_and(|p| p.is_file()) {
                    report.findings.push((
                        path_str,
                        format!(
                            "dangling head `{name}`: missing operation file in {}",
                            ops_dir.display()
                        ),
                    ));
                } else if let Err(err) = self.load_op_exact(&name) {
                    report.findings.push((
                        path_str,
                        format!("head `{name}` references corrupt operation: {err}"),
                    ));
                }
            }
        }

        // 3. Verify every `ops/<xx>/<rest>.json` and legacy flat `ops/<id>.json`.
        if ops_dir.is_dir() {
            for (name, path, is_file, is_dir) in sorted_dir_entries(&ops_dir)? {
                if name.ends_with(".tmp") || name.starts_with('.') {
                    continue;
                }
                let path_str = path.display().to_string();
                if is_dir {
                    if is_two_hex_dir_name(&name) {
                        for (child_name, child_path, child_is_file, _) in sorted_dir_entries(&path)?
                        {
                            if child_name.ends_with(".tmp") || child_name.starts_with('.') {
                                continue;
                            }
                            let child_str = child_path.display().to_string();
                            if !child_is_file {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected non-file entry `{child_name}` in ops/{name}/"
                                    ),
                                ));
                                continue;
                            }
                            let Some(rest) = child_name.strip_suffix(".json") else {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected non-json entry `{child_name}` in ops/{name}/"
                                    ),
                                ));
                                continue;
                            };
                            if rest.is_empty() {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected empty-stem json entry `{child_name}` in ops/{name}/"
                                    ),
                                ));
                                continue;
                            }
                            let full_id = format!("{name}{rest}");
                            verify_single_op_file(&child_path, &full_id, &views_dir, &mut report);
                        }
                    } else {
                        report.findings.push((
                            path_str,
                            format!("unexpected non-2-hex directory `{name}` in ops/"),
                        ));
                    }
                    continue;
                }
                if !is_file {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-file entry `{name}` in ops/"),
                    ));
                    continue;
                }
                let Some(stem) = name.strip_suffix(".json") else {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-json entry `{name}` in ops/"),
                    ));
                    continue;
                };
                if stem.is_empty() {
                    report.findings.push((
                        path_str,
                        format!("unexpected empty-stem json entry `{name}` in ops/"),
                    ));
                    continue;
                }
                verify_single_op_file(&path, stem, &views_dir, &mut report);
            }
        }

        // 4. Verify every `views/<xx>/<rest>.json` and legacy flat `views/<id>.json`.
        if views_dir.is_dir() {
            for (name, path, is_file, is_dir) in sorted_dir_entries(&views_dir)? {
                if name.ends_with(".tmp") || name.starts_with('.') {
                    continue;
                }
                let path_str = path.display().to_string();
                if is_dir {
                    if is_two_hex_dir_name(&name) {
                        for (child_name, child_path, child_is_file, _) in sorted_dir_entries(&path)?
                        {
                            if child_name.ends_with(".tmp") || child_name.starts_with('.') {
                                continue;
                            }
                            let child_str = child_path.display().to_string();
                            if !child_is_file {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected non-file entry `{child_name}` in views/{name}/"
                                    ),
                                ));
                                continue;
                            }
                            let Some(rest) = child_name.strip_suffix(".json") else {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected non-json entry `{child_name}` in views/{name}/"
                                    ),
                                ));
                                continue;
                            };
                            if rest.is_empty() {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected empty-stem json entry `{child_name}` in views/{name}/"
                                    ),
                                ));
                                continue;
                            }
                            let full_id = format!("{name}{rest}");
                            verify_single_view_file(&child_path, &full_id, &mut report);
                        }
                    } else {
                        report.findings.push((
                            path_str,
                            format!("unexpected non-2-hex directory `{name}` in views/"),
                        ));
                    }
                    continue;
                }
                if !is_file {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-file entry `{name}` in views/"),
                    ));
                    continue;
                }
                let Some(stem) = name.strip_suffix(".json") else {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-json entry `{name}` in views/"),
                    ));
                    continue;
                };
                if stem.is_empty() {
                    report.findings.push((
                        path_str,
                        format!("unexpected empty-stem json entry `{name}` in views/"),
                    ));
                    continue;
                }
                verify_single_view_file(&path, stem, &mut report);
            }
        }

        // 5. Verify any persisted writer pin records in `pins/`.
        let pins_dir = jdir.join("pins");
        if pins_dir.is_dir() {
            for (name, path, is_file, _) in sorted_dir_entries(&pins_dir)? {
                if name.ends_with(".tmp") || name.starts_with('.') || !is_file {
                    continue;
                }
                if !name.ends_with(".pin") {
                    continue;
                }
                let path_str = path.display().to_string();
                match read_file_if_exists_retrying(&path) {
                    Ok(Some(bytes)) => {
                        if let Err(err) = serde_json::from_slice::<WriterPinRecord>(&bytes) {
                            report
                                .findings
                                .push((path_str, format!("corrupt writer pin JSON: {err}")));
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        report
                            .findings
                            .push((path_str, format!("unreadable writer pin: {err}")));
                    }
                }
            }
        }

        Ok(report)
    }

    /// Remove orphaned `.tmp` files under `ops/`, `views/`, `heads/`, `pins/`, and `inflight/`.
    pub fn clean_orphan_temps(&self) -> Result<usize, KineticError> {
        let jdir = journal_dir(&self.common_dir);
        if !jdir.is_dir() {
            return Ok(0);
        }
        let mut removed = 0usize;
        for sub in JOURNAL_SUBDIRS {
            let dir = jdir.join(sub);
            removed += clean_orphan_tmp_files(&dir)?;
        }
        Ok(removed)
    }

    /// Inspect `heads/` and remove dangling head pointers ONLY when at least one valid
    /// head (`ops/<id>.json` and its view both load cleanly) remains.
    ///
    /// Acquires `gc.lock` before inspecting/modifying `heads/`, propagates transient I/O
    /// errors fail-closed without deleting healthy heads, and fails closed if all heads
    /// are dangling so committed history is never silently wiped.
    pub fn recover_dangling_heads(&self) -> Result<Vec<String>, KineticError> {
        let jdir = journal_dir(&self.common_dir);
        let heads_dir = journal_heads_dir(&self.common_dir);
        if !jdir.is_dir() || !heads_dir.is_dir() {
            return Ok(Vec::new());
        }
        let _lock = GcLockGuard::acquire(&jdir.join("gc.lock"))?;
        let heads = self.head_op_ids()?;
        if heads.is_empty() {
            return Ok(Vec::new());
        }
        let mut valid_heads = Vec::new();
        let mut dangling_heads = Vec::new();
        for head_id in heads {
            let head_path = heads_dir.join(&head_id);
            let Some(bytes) = read_file_if_exists_retrying(&head_path)? else {
                // Head was superseded/removed concurrently by an active writer; skip.
                continue;
            };
            let content_ok = std::str::from_utf8(&bytes)
                .map(|contents| contents.trim() == head_id)
                .unwrap_or(false);
            if !content_ok {
                dangling_heads.push(head_id);
                continue;
            }
            match self
                .load_op_exact(&head_id)
                .and_then(|op| self.load_view(&op.view_id))
            {
                Ok(_) => valid_heads.push(head_id),
                Err(
                    KineticError::NotFound(_)
                    | KineticError::InvalidOp(_)
                    | KineticError::InvalidFormat(_)
                    | KineticError::Json(_),
                ) => {
                    dangling_heads.push(head_id);
                }
                Err(err) => return Err(err),
            }
        }
        if dangling_heads.is_empty() {
            return Ok(Vec::new());
        }
        if valid_heads.is_empty() {
            return Err(KineticError::InvalidOp(format!(
                "refusing to recover dangling head(s) [{}]: zero valid heads remain",
                dangling_heads.join(", ")
            )));
        }
        for head_id in &dangling_heads {
            remove_file_if_exists(&heads_dir.join(head_id))?;
        }
        if let Some(first) = dangling_heads.first() {
            // `sync_parent_dir` syncs `path.parent()`, so passing a child path inside
            // `heads_dir` fsyncs `heads/` itself after unlinking dangling heads.
            crate::atomic::sync_parent_dir(&heads_dir.join(first))?;
        }
        Ok(dangling_heads)
    }

    /// Scan all surviving `RepoView` snapshots in `journal/views/` (both 2-hex sharded
    /// and legacy flat) and collect every referenced Git commit OID hex across `refs`,
    /// `workspaces`, `visible_heads`, `change_index`, and `head_oid`.
    pub fn collect_retained_commit_oids(&self) -> Result<BTreeSet<String>, KineticError> {
        let mut oids = BTreeSet::new();
        let views_dir = journal_views_dir(&self.common_dir);
        if !views_dir.is_dir() {
            return Ok(oids);
        }
        for (full_id, path) in list_object_files(&views_dir, "json")? {
            let Some(bytes) = read_file_if_exists_retrying(&path)? else {
                continue;
            };
            let actual = sha256_hex(&bytes);
            if actual != full_id {
                return Err(KineticError::InvalidFormat(format!(
                    "corrupt view `{full_id}`: content sha256 `{actual}` does not match filename"
                )));
            }
            let view: RepoView = serde_json::from_slice(&bytes)?;
            if let Some(h) = view.head_oid {
                oids.insert(h);
            }
            for state in view.refs.values() {
                for t in state.targets() {
                    oids.insert(t.to_string());
                }
            }
            for ws in view.workspaces.values() {
                oids.insert(ws.commit_oid.clone());
            }
            for head in view.visible_heads {
                oids.insert(head);
            }
            for commits in view.change_index.values() {
                for c in commits {
                    oids.insert(c.clone());
                }
            }
        }
        Ok(oids)
    }
}

fn verify_single_op_file(
    path: &Path,
    expected_id: &str,
    views_dir: &Path,
    report: &mut JournalIntegrityReport,
) {
    let path_str = path.display().to_string();
    report.checked_ops += 1;
    let bytes = match read_file_if_exists_retrying(path) {
        Ok(Some(b)) => b,
        Ok(None) => {
            report.checked_ops = report.checked_ops.saturating_sub(1);
            return;
        }
        Err(err) => {
            report
                .findings
                .push((path_str, format!("unreadable operation file: {err}")));
            return;
        }
    };
    let op: Operation = match serde_json::from_slice(&bytes) {
        Ok(o) => o,
        Err(err) => {
            report
                .findings
                .push((path_str, format!("corrupt operation JSON: {err}")));
            return;
        }
    };
    if op.op_id != expected_id {
        report.findings.push((
            path_str.clone(),
            format!(
                "operation op_id `{}` does not match filename stem `{expected_id}`",
                op.op_id
            ),
        ));
    }
    match compute_operation_id(&op) {
        Ok(expected) if expected != op.op_id => {
            report.findings.push((
                path_str.clone(),
                format!(
                    "operation body sha256 `{expected}` does not match op_id `{}`",
                    op.op_id
                ),
            ));
        }
        Ok(_) => {}
        Err(err) => {
            report.findings.push((
                path_str.clone(),
                format!("failed to compute operation body hash: {err}"),
            ));
        }
    }
    if !resolve_object_path(views_dir, &op.view_id, "json").is_some_and(|p| p.is_file()) {
        report.findings.push((
            path_str,
            format!(
                "operation `{expected_id}` references missing view `{}`",
                op.view_id
            ),
        ));
    }
}

fn verify_single_view_file(path: &Path, expected_id: &str, report: &mut JournalIntegrityReport) {
    let path_str = path.display().to_string();
    report.checked_views += 1;
    let bytes = match read_file_if_exists_retrying(path) {
        Ok(Some(b)) => b,
        Ok(None) => {
            report.checked_views = report.checked_views.saturating_sub(1);
            return;
        }
        Err(err) => {
            report
                .findings
                .push((path_str, format!("unreadable view file: {err}")));
            return;
        }
    };
    let actual = sha256_hex(&bytes);
    if actual != expected_id {
        report.findings.push((
            path_str.clone(),
            format!("view content sha256 `{actual}` does not match filename stem `{expected_id}`"),
        ));
    }
    if let Err(err) = serde_json::from_slice::<RepoView>(&bytes) {
        report
            .findings
            .push((path_str, format!("corrupt view JSON: {err}")));
    }
}

const STALE_LOCK_SECS: u64 = 30;
const GC_LOCK_MAX_ATTEMPTS: u64 = 500;
const JOURNAL_SUBDIRS: [&str; 5] = ["heads", "ops", "views", "pins", "inflight"];
static PIN_SEQ: AtomicU64 = AtomicU64::new(0);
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

fn compute_operation_id(op: &Operation) -> Result<String, KineticError> {
    let body = OperationBody {
        parent_ops: op.parent_ops.clone(),
        view_id: op.view_id.clone(),
        timestamp_ms: op.timestamp_ms,
        actor: op.actor.clone(),
        workspace_id: op.workspace_id.clone(),
        command: op.command.clone(),
        description: op.description.clone(),
        is_checkpoint: op.is_checkpoint,
    };
    let body_bytes = serde_json::to_vec(&body)?;
    Ok(sha256_hex(&body_bytes))
}

fn is_vanishing_entry_error(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::NotFound {
        return true;
    }
    #[cfg(windows)]
    if err.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5) | Some(32))
    {
        return true;
    }
    false
}

fn sorted_dir_entries(dir: &Path) -> Result<Vec<(String, PathBuf, bool, bool)>, KineticError> {
    let mut entries = Vec::new();
    let read_dir = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(entries),
        Err(err) => return Err(err.into()),
    };
    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(err) if is_vanishing_entry_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(err) if is_vanishing_entry_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        entries.push((name, path, ft.is_file(), ft.is_dir()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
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
fn quarantine_for_gc(dir: &Path, path: &Path) -> Result<Option<PathBuf>, KineticError> {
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
fn restore_quarantined_file(quarantine: &Path, orig_path: &Path) -> Result<(), KineticError> {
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

struct GcLockGuard {
    path: PathBuf,
    payload: String,
}

impl GcLockGuard {
    fn acquire(path: &Path) -> Result<Self, KineticError> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::write_content_addressed;
    use crate::format::{kinetic_root, sharded_object_path};
    use tempfile::TempDir;

    #[test]
    fn open_readonly_creates_zero_directories_or_files() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open_readonly(dir.path()).unwrap();
        assert!(journal.head_op_ids().unwrap().is_empty());
        assert!(journal.op_log(0).unwrap().is_empty());
        assert!(journal.collect_retained_commit_oids().unwrap().is_empty());
        assert!(!kinetic_root(dir.path()).exists());
    }

    #[test]
    fn gc_journal_preserves_immutable_op_json_and_retains_skewed_heads() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();

        let mut prev: Vec<String> = Vec::new();
        let mut chain = Vec::new();
        for i in 0..8usize {
            let mut v = RepoView::default();
            v.refs.insert(
                "refs/heads/main".into(),
                RefState::resolved(format!("{:040x}", i + 1)),
            );
            let op = journal
                .commit_op(
                    prev,
                    &v,
                    "tester",
                    "default",
                    vec!["arks".into(), "commit".into()],
                    format!("step {i}"),
                )
                .unwrap();
            prev = vec![op.op_id.clone()];
            chain.push(op);
        }

        // Inject a legacy-flat concurrent head with heavily skewed old wall-clock timestamp (ts = 1).
        let skewed_view = RepoView {
            head_oid: Some(format!("{:040x}", 999)),
            ..RepoView::default()
        };
        let view_bytes = serde_json::to_vec(&skewed_view).unwrap();
        let view_id = sha256_hex(&view_bytes);
        write_content_addressed(
            &journal_views_dir(dir.path()),
            &view_id,
            "json",
            &view_bytes,
        )
        .unwrap();
        let skewed_body = OperationBody {
            parent_ops: vec![chain[0].op_id.clone()],
            view_id: view_id.clone(),
            timestamp_ms: 1,
            actor: "skewed".into(),
            workspace_id: "ws-skew".into(),
            command: vec!["arks".into(), "commit".into()],
            description: "clock-skewed head".into(),
            is_checkpoint: false,
        };
        let skewed_op_id = sha256_hex(&serde_json::to_vec(&skewed_body).unwrap());
        let skewed_op = Operation {
            op_id: skewed_op_id.clone(),
            parent_ops: skewed_body.parent_ops,
            view_id,
            timestamp_ms: skewed_body.timestamp_ms,
            actor: skewed_body.actor,
            workspace_id: skewed_body.workspace_id,
            command: skewed_body.command,
            description: skewed_body.description,
            is_checkpoint: false,
        };
        let skewed_bytes = serde_json::to_vec(&skewed_op).unwrap();
        write_content_addressed(
            &journal_ops_dir(dir.path()),
            &skewed_op_id,
            "json",
            &skewed_bytes,
        )
        .unwrap();
        write_atomic(
            &journal_heads_dir(dir.path()).join(&skewed_op_id),
            format!("{skewed_op_id}\n").as_bytes(),
        )
        .unwrap();

        // Snapshot exact raw bytes of every op before GC to assert zero in-place mutation.
        let ops_dir = journal_ops_dir(dir.path());
        let mut before_bytes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for op in chain.iter().chain(std::iter::once(&skewed_op)) {
            let p = resolve_object_path(&ops_dir, &op.op_id, "json").unwrap();
            before_bytes.insert(op.op_id.clone(), fs::read(p).unwrap());
        }

        let report = journal.gc_journal(3).unwrap();
        assert_eq!(report.retained_ops, 3);
        assert!(report.pruned_ops >= 5);
        assert!(report.checkpoint_op_id.is_some());
        assert!(!journal_dir(dir.path()).join("gc.lock").exists());

        // Skewed active head MUST still exist and be loadable!
        assert!(journal.load_op(&skewed_op_id).is_ok());
        assert_eq!(journal.head_op_ids().unwrap().len(), 2);

        // Every surviving op file (sharded or legacy flat) must remain byte-for-byte identical.
        for (stem, path) in list_object_files(&ops_dir, "json").unwrap() {
            let after = fs::read(path).unwrap();
            assert_eq!(
                before_bytes.get(&stem).map(Vec::as_slice),
                Some(after.as_slice()),
                "gc_journal mutated op file {stem} in place!"
            );
        }

        // `op_log` must gracefully stop at pruned parent boundaries.
        let log = journal.op_log(0).unwrap();
        assert_eq!(log.len(), 3);
    }

    #[test]
    fn collect_retained_commit_oids_scans_all_view_fields() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();

        let o_head = format!("{:040x}", 1);
        let o_ref = format!("{:040x}", 2);
        let o_conf_a = format!("{:040x}", 3);
        let o_conf_b = format!("{:040x}", 4);
        let o_ws = format!("{:040x}", 5);
        let o_vis = format!("{:040x}", 6);
        let o_chg = format!("{:040x}", 7);

        let mut view = RepoView {
            head_oid: Some(o_head.clone()),
            ..RepoView::default()
        };
        view.refs
            .insert("refs/heads/main".into(), RefState::resolved(o_ref.clone()));
        view.refs.insert(
            "refs/heads/conf".into(),
            RefState::Conflicted(vec![o_conf_a.clone(), o_conf_b.clone()]),
        );
        view.workspaces.insert(
            "ws1".into(),
            WorkspaceView {
                workspace_id: "ws1".into(),
                commit_oid: o_ws.clone(),
                change_uid: None,
            },
        );
        view.visible_heads.insert(o_vis.clone());
        view.change_index
            .insert("00000000000000000000000001".into(), vec![o_chg.clone()]);

        journal
            .commit_op(vec![], &view, "tester", "default", vec![], "seed")
            .unwrap();

        let retained = journal.collect_retained_commit_oids().unwrap();
        for expected in [&o_head, &o_ref, &o_conf_a, &o_conf_b, &o_ws, &o_vis, &o_chg] {
            assert!(retained.contains(expected), "missing {expected}");
        }
    }

    #[test]
    fn load_view_and_load_op_fail_closed_on_bitflip_and_id_mismatch() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();

        let mut view = RepoView::default();
        view.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved("0000000000000000000000000000000000000001"),
        );
        let op = journal
            .commit_op(vec![], &view, "tester", "default", vec![], "seed")
            .unwrap();

        // Bitflip inside sharded view JSON while keeping valid JSON syntax -> must fail SHA-256 check.
        let view_path =
            resolve_object_path(&journal_views_dir(dir.path()), &op.view_id, "json").unwrap();
        assert_eq!(
            view_path,
            sharded_object_path(&journal_views_dir(dir.path()), &op.view_id, "json").unwrap()
        );
        let orig_view = fs::read_to_string(&view_path).unwrap();
        let flipped_view = orig_view.replacen(
            "0000000000000000000000000000000000000001",
            "0000000000000000000000000000000000000002",
            1,
        );
        assert_ne!(orig_view, flipped_view);
        fs::write(&view_path, flipped_view.as_bytes()).unwrap();
        assert!(matches!(
            journal.load_view(&op.view_id),
            Err(KineticError::InvalidFormat(_))
        ));
        fs::write(&view_path, orig_view.as_bytes()).unwrap();
        assert!(journal.load_view(&op.view_id).is_ok());

        // Bitflip inside sharded op JSON while keeping valid JSON syntax -> must fail body SHA-256 check.
        let op_path = resolve_object_path(&journal_ops_dir(dir.path()), &op.op_id, "json").unwrap();
        assert_eq!(
            op_path,
            sharded_object_path(&journal_ops_dir(dir.path()), &op.op_id, "json").unwrap()
        );
        let orig_op = fs::read_to_string(&op_path).unwrap();
        let flipped_op = orig_op.replacen("\"seed\"", "\"tampered\"", 1);
        assert_ne!(orig_op, flipped_op);
        fs::write(&op_path, flipped_op.as_bytes()).unwrap();
        assert!(matches!(
            journal.load_op(&op.op_id),
            Err(KineticError::InvalidOp(_))
        ));

        // Embedded op_id mismatch against filename stem -> must fail closed.
        let mut forged = op.clone();
        forged.op_id = "f".repeat(64);
        fs::write(&op_path, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert!(matches!(
            journal.load_op(&op.op_id),
            Err(KineticError::InvalidOp(_))
        ));
    }

    #[test]
    fn writer_pin_protects_stalled_writer_across_gc_and_reclaims_dead_pin() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();

        let mut prev = Vec::new();
        let mut chain = Vec::new();
        for i in 0..6usize {
            let mut v = RepoView::default();
            v.refs.insert(
                "refs/heads/main".into(),
                RefState::resolved(format!("{:040x}", i + 1)),
            );
            let op = journal
                .commit_op(prev, &v, "tester", "default", vec![], format!("step {i}"))
                .unwrap();
            prev = vec![op.op_id.clone()];
            chain.push(op);
        }

        // Simulate a stalled writer that has pinned parent `chain[1]`, computed & written
        // its view and op, and has not yet published `heads/<op_inflight>`.
        let inflight_view = RepoView {
            head_oid: Some(format!("{:040x}", 777)),
            ..RepoView::default()
        };
        let inflight_view_bytes = serde_json::to_vec(&inflight_view).unwrap();
        let inflight_view_id = sha256_hex(&inflight_view_bytes);
        let inflight_body = OperationBody {
            parent_ops: vec![chain[1].op_id.clone()],
            view_id: inflight_view_id.clone(),
            timestamp_ms: now_ms(),
            actor: "stalled".into(),
            workspace_id: "ws-stalled".into(),
            command: vec!["arks".into(), "commit".into()],
            description: "stalled writer".into(),
            is_checkpoint: false,
        };
        let inflight_op_id = sha256_hex(&serde_json::to_vec(&inflight_body).unwrap());
        let inflight_op = Operation {
            op_id: inflight_op_id.clone(),
            parent_ops: inflight_body.parent_ops,
            view_id: inflight_view_id.clone(),
            timestamp_ms: inflight_body.timestamp_ms,
            actor: inflight_body.actor,
            workspace_id: inflight_body.workspace_id,
            command: inflight_body.command,
            description: inflight_body.description,
            is_checkpoint: false,
        };

        let mut pin = journal
            .pin_writer(vec![chain[1].op_id.clone()], None, None)
            .unwrap();
        pin.update_view(inflight_view_id.clone()).unwrap();
        pin.update_op(inflight_op_id.clone()).unwrap();
        let pin_path = pin.path().to_path_buf();
        assert!(pin_path.is_file());

        write_content_addressed(
            &journal_views_dir(dir.path()),
            &inflight_view_id,
            "json",
            &inflight_view_bytes,
        )
        .unwrap();
        write_content_addressed(
            &journal_ops_dir(dir.path()),
            &inflight_op_id,
            "json",
            &serde_json::to_vec(&inflight_op).unwrap(),
        )
        .unwrap();

        let report = journal.gc_journal(1).unwrap();
        assert!(report.pruned_ops >= 3);
        assert!(journal.load_at_op(&chain[5].op_id).is_ok());
        assert!(journal.load_at_op(&chain[1].op_id).is_ok());
        assert!(journal.load_at_op(&inflight_op_id).is_ok());
        assert!(journal.load_view(&inflight_view_id).is_ok());

        drop(pin);
        assert!(!pin_path.exists());

        #[cfg(target_os = "linux")]
        {
            // Plant a dead-PID pin and dead-PID gc.lock; Linux `/proc/<pid>` check must
            // reclaim both immediately and allow pruning of the unreferenced op/view.
            let dead_pin_path = journal_dir(dir.path()).join("pins").join("999999999-0.pin");
            let dead_record = WriterPinRecord {
                pid: 999_999_999,
                started_ms: now_ms(),
                parent_ops: vec![chain[1].op_id.clone()],
                view_id: Some(inflight_view_id.clone()),
                op_id: Some(inflight_op_id.clone()),
            };
            write_atomic(&dead_pin_path, &serde_json::to_vec(&dead_record).unwrap()).unwrap();
            let lock_path = journal_dir(dir.path()).join("gc.lock");
            fs::write(&lock_path, b"pid=999999999\n").unwrap();

            let report2 = journal.gc_journal(1).unwrap();
            assert!(report2.pruned_ops >= 2);
            assert!(!dead_pin_path.exists());
            assert!(!lock_path.exists());
            assert!(journal.load_op(&inflight_op_id).is_err());
            assert!(journal.load_view(&inflight_view_id).is_err());
            assert!(journal.load_at_op(&chain[5].op_id).is_ok());
        }
    }

    #[test]
    fn gc_journal_fails_closed_on_corrupt_head_without_pruning() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();

        let mut prev = Vec::new();
        let mut chain = Vec::new();
        for i in 0..4usize {
            let mut v = RepoView::default();
            v.refs.insert(
                "refs/heads/main".into(),
                RefState::resolved(format!("{:040x}", i + 1)),
            );
            let op = journal
                .commit_op(prev, &v, "tester", "default", vec![], format!("step {i}"))
                .unwrap();
            prev = vec![op.op_id.clone()];
            chain.push(op);
        }

        let head_op_path =
            resolve_object_path(&journal_ops_dir(dir.path()), &chain[3].op_id, "json").unwrap();
        fs::write(&head_op_path, b"{truncated").unwrap();

        assert!(journal.gc_journal(1).is_err());
        // Nothing underneath the corrupt head may be pruned.
        for op in &chain[..3] {
            assert!(journal.load_at_op(&op.op_id).is_ok());
        }
    }

    #[test]
    fn verify_integrity_clean_orphan_temps_and_recover_dangling_heads() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();

        let mut v0 = RepoView::default();
        v0.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(format!("{:040x}", 1)),
        );
        let root = journal
            .commit_op(vec![], &v0, "tester", "default", vec![], "root")
            .unwrap();

        let mut v1 = v0.clone();
        v1.refs.insert(
            "refs/heads/a".into(),
            RefState::resolved(format!("{:040x}", 2)),
        );
        let h1 = journal
            .commit_op(
                vec![root.op_id.clone()],
                &v1,
                "a",
                "ws-a",
                vec![],
                "branch a",
            )
            .unwrap();

        let mut v2 = v0.clone();
        v2.refs.insert(
            "refs/heads/b".into(),
            RefState::resolved(format!("{:040x}", 3)),
        );
        let h2 = journal
            .commit_op(
                vec![root.op_id.clone()],
                &v2,
                "b",
                "ws-b",
                vec![],
                "branch b",
            )
            .unwrap();

        let clean = journal.verify_integrity().unwrap();
        assert!(clean.findings.is_empty(), "{:?}", clean.findings);
        assert!(clean.orphan_tmp_files.is_empty());
        assert_eq!(clean.checked_heads, 2);
        assert_eq!(clean.checked_ops, 3);
        assert_eq!(clean.checked_views, 3);

        // Seed orphan `.tmp` files across all five journal subdirectories AND inside 2-hex buckets.
        let jdir = journal_dir(dir.path());
        for sub in JOURNAL_SUBDIRS {
            let sub_dir = jdir.join(sub);
            fs::create_dir_all(&sub_dir).unwrap();
            fs::write(sub_dir.join(".orphan.123.0.tmp"), b"partial").unwrap();
        }
        let sharded_op_bucket = journal_ops_dir(dir.path()).join(&root.op_id[..2]);
        let sharded_view_bucket = journal_views_dir(dir.path()).join(&root.view_id[..2]);
        fs::write(sharded_op_bucket.join(".sharded.123.1.tmp"), b"torn").unwrap();
        fs::write(sharded_view_bucket.join(".sharded.123.2.tmp"), b"torn").unwrap();

        let with_tmps = journal.verify_integrity().unwrap();
        assert_eq!(with_tmps.orphan_tmp_files.len(), 7);
        assert!(with_tmps.findings.is_empty());
        assert_eq!(journal.clean_orphan_temps().unwrap(), 7);
        assert!(
            journal
                .verify_integrity()
                .unwrap()
                .orphan_tmp_files
                .is_empty()
        );

        // Plant a dangling head alongside the two valid heads.
        let dangling_id = "d".repeat(64);
        write_atomic(
            &journal_heads_dir(dir.path()).join(&dangling_id),
            format!("{dangling_id}\n").as_bytes(),
        )
        .unwrap();
        let with_dangling = journal.verify_integrity().unwrap();
        assert!(!with_dangling.findings.is_empty());

        let recovered = journal.recover_dangling_heads().unwrap();
        assert_eq!(recovered, vec![dangling_id.clone()]);
        assert!(journal.recover_dangling_heads().unwrap().is_empty());
        assert_eq!(journal.head_op_ids().unwrap().len(), 2);
        assert!(journal.verify_integrity().unwrap().findings.is_empty());

        // If ALL heads are dangling, `recover_dangling_heads` MUST fail closed.
        remove_file_if_exists(&journal_heads_dir(dir.path()).join(&h1.op_id)).unwrap();
        remove_file_if_exists(&journal_heads_dir(dir.path()).join(&h2.op_id)).unwrap();
        write_atomic(
            &journal_heads_dir(dir.path()).join(&dangling_id),
            format!("{dangling_id}\n").as_bytes(),
        )
        .unwrap();
        assert!(matches!(
            journal.recover_dangling_heads(),
            Err(KineticError::InvalidOp(_))
        ));
        assert!(journal_heads_dir(dir.path()).join(&dangling_id).is_file());
    }

    #[test]
    fn quarantine_and_restore_handles_revival_and_concurrent_rewrite() {
        let dir = TempDir::new().unwrap();
        let orig = dir.path().join("view.json");
        let payload = br#"{"head_oid":null}"#;
        fs::write(&orig, payload).unwrap();

        // Standard quarantine + restore returns file cleanly with zero leftover `.tmp`.
        let q1 = quarantine_for_gc(dir.path(), &orig).unwrap().unwrap();
        assert!(!orig.exists());
        assert!(q1.is_file());
        restore_quarantined_file(&q1, &orig).unwrap();
        assert_eq!(fs::read(&orig).unwrap(), payload);
        assert!(!q1.exists());

        // Quarantine + concurrent re-materialization at `orig` still succeeds and cleans `.tmp`.
        let q2 = quarantine_for_gc(dir.path(), &orig).unwrap().unwrap();
        assert!(!orig.exists());
        fs::write(&orig, payload).unwrap();
        restore_quarantined_file(&q2, &orig).unwrap();
        assert_eq!(fs::read(&orig).unwrap(), payload);
        assert!(!q2.exists());

        // Missing candidate returns `Ok(None)`.
        let missing = dir.path().join("absent.json");
        assert!(quarantine_for_gc(dir.path(), &missing).unwrap().is_none());
    }

    #[test]
    fn gc_journal_unwritten_inflight_pins_do_not_consume_retain_count_budget() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();

        let mut prev = Vec::new();
        let mut chain = Vec::new();
        for i in 0..6usize {
            let mut v = RepoView::default();
            v.refs.insert(
                "refs/heads/main".into(),
                RefState::resolved(format!("{:040x}", i + 1)),
            );
            let op = journal
                .commit_op(prev, &v, "tester", "default", vec![], format!("step {i}"))
                .unwrap();
            prev = vec![op.op_id.clone()];
            chain.push(op);
        }

        // Hold 4 live pins referencing unwritten in-flight `op_id`s.
        let mut pins = Vec::new();
        for k in 1..=4usize {
            let fake_op = format!("{k:064x}");
            pins.push(journal.pin_writer(vec![], None, Some(fake_op)).unwrap());
        }

        let report = journal.gc_journal(4).unwrap();
        assert_eq!(
            report.retained_ops, 4,
            "unwritten pinned op_ids must not consume committed retain_count budget"
        );
        assert_eq!(report.pruned_ops, 2);
        for op in &chain[2..] {
            assert!(journal.load_at_op(&op.op_id).is_ok());
        }
        for op in &chain[..2] {
            assert!(journal.load_op(&op.op_id).is_err());
        }
        drop(pins);
    }

    #[test]
    fn gc_lock_reclaim_serialization_enforces_mutual_exclusion() {
        use std::sync::{Arc, Barrier, atomic::AtomicUsize};

        let dir = TempDir::new().unwrap();
        let lock_path = Arc::new(dir.path().join("gc.lock"));
        let reclaim_path = lock_path.with_extension("reclaim.lock");

        #[cfg(target_os = "linux")]
        {
            fs::write(lock_path.as_path(), b"pid=999999999\n").unwrap();
            fs::write(&reclaim_path, b"pid=999999998\n").unwrap();
        }

        let workers = 6usize;
        let barrier = Arc::new(Barrier::new(workers));
        let active = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::with_capacity(workers);

        for _ in 0..workers {
            let lp = Arc::clone(&lock_path);
            let b = Arc::clone(&barrier);
            let act = Arc::clone(&active);
            handles.push(std::thread::spawn(move || {
                b.wait();
                let guard = GcLockGuard::acquire(&lp).unwrap();
                let prev = act.fetch_add(1, Ordering::SeqCst);
                assert_eq!(prev, 0, "GcLockGuard violated mutual exclusion!");
                std::thread::sleep(std::time::Duration::from_millis(2));
                act.fetch_sub(1, Ordering::SeqCst);
                drop(guard);
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
        assert!(!lock_path.exists());
        assert!(!reclaim_path.exists());
    }

    #[test]
    fn recover_dangling_heads_propagates_io_errors_fail_closed() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();

        let mut v = RepoView::default();
        v.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(format!("{:040x}", 1)),
        );
        let healthy = journal
            .commit_op(vec![], &v, "tester", "default", vec![], "healthy")
            .unwrap();

        // Plant a head whose `ops/<id>.json` is a directory so reading it yields a real I/O error.
        let io_err_id = "e".repeat(64);
        let io_head_path = journal_heads_dir(dir.path()).join(&io_err_id);
        write_atomic(&io_head_path, format!("{io_err_id}\n").as_bytes()).unwrap();
        fs::create_dir_all(journal_ops_dir(dir.path()).join(format!("{io_err_id}.json"))).unwrap();

        assert!(matches!(
            journal.recover_dangling_heads(),
            Err(KineticError::Io(_))
        ));
        assert!(io_head_path.is_file());
        assert!(journal_heads_dir(dir.path()).join(&healthy.op_id).is_file());
        assert!(!journal_dir(dir.path()).join("gc.lock").exists());
    }

    #[test]
    fn sharded_ops_views_prefix_resolution_and_non_hex_dir_findings() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();

        let mut view = RepoView::default();
        view.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(format!("{:040x}", 42)),
        );
        let op1 = journal
            .commit_op(vec![], &view, "tester", "default", vec![], "op 1")
            .unwrap();
        // Second commit with identical view reuses existing immutable CAS view file cleanly.
        let op2 = journal
            .commit_op(
                vec![op1.op_id.clone()],
                &view,
                "tester",
                "default",
                vec![],
                "op 2",
            )
            .unwrap();
        assert_eq!(op1.view_id, op2.view_id);

        // Prefix resolution works across 1-char (when unique), 2-char, 8-char, and full IDs.
        assert_eq!(journal.resolve_op_id(&op1.op_id[..8]).unwrap(), op1.op_id);
        assert_eq!(journal.resolve_op_id(&op2.op_id[..8]).unwrap(), op2.op_id);
        if op1.op_id.as_bytes()[0] != op2.op_id.as_bytes()[0] {
            assert_eq!(journal.resolve_op_id(&op1.op_id[..1]).unwrap(), op1.op_id);
        }

        // Non-2-hex directories and nested subdirs inside 2-hex buckets MUST be flagged.
        fs::create_dir_all(journal_ops_dir(dir.path()).join("zz")).unwrap();
        fs::create_dir_all(journal_views_dir(dir.path()).join("nothex")).unwrap();
        fs::create_dir_all(
            journal_ops_dir(dir.path())
                .join(&op1.op_id[..2])
                .join("nested"),
        )
        .unwrap();

        let rep = journal.verify_integrity().unwrap();
        assert!(
            rep.findings
                .iter()
                .any(|(_, msg)| msg.contains("unexpected non-2-hex directory `zz`")),
            "expected non-2-hex dir finding in ops/, got {:?}",
            rep.findings
        );
        assert!(
            rep.findings
                .iter()
                .any(|(_, msg)| msg.contains("unexpected non-2-hex directory `nothex`")),
            "expected non-2-hex dir finding in views/, got {:?}",
            rep.findings
        );
        assert!(
            rep.findings
                .iter()
                .any(|(_, msg)| msg.contains("unexpected non-file entry `nested`")),
            "expected nested subdir finding inside 2-hex bucket, got {:?}",
            rep.findings
        );
    }

    #[test]
    fn resolve_op_id_handles_multibyte_utf8_prefix_and_commit_heals_same_len_bitflip() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::open(dir.path()).unwrap();
        let view = RepoView::default();
        let op1 = journal
            .commit_op(
                Vec::new(),
                &view,
                "tester",
                "default",
                vec!["draft".into()],
                "first",
            )
            .unwrap();

        // Byte index 2 falls inside the 2-byte UTF-8 character U+00E9; must return Err, never panic.
        let multibyte = "a\u{00e9}";
        assert!(!multibyte.is_char_boundary(2));
        let err = journal.resolve_op_id(multibyte).unwrap_err();
        assert!(
            matches!(err, KineticError::NotFound(_) | KineticError::InvalidOp(_)),
            "unexpected error for multibyte prefix: {err:?}"
        );

        // Corrupt a single byte in the sharded view file (same length) and verify a subsequent
        // commit referencing the same view heals the corrupted bytes atomically.
        let view_path =
            sharded_object_path(&journal_views_dir(dir.path()), &op1.view_id, "json").unwrap();
        let mut corrupted = fs::read(&view_path).unwrap();
        assert!(!corrupted.is_empty());
        corrupted[0] ^= 0xff;
        fs::write(&view_path, &corrupted).unwrap();
        assert!(!journal.verify_integrity().unwrap().findings.is_empty());

        let _op2 = journal
            .commit_op(
                vec![op1.op_id],
                &view,
                "tester",
                "default",
                vec!["draft".into()],
                "heal",
            )
            .unwrap();
        let healed = journal.verify_integrity().unwrap();
        assert!(
            healed.findings.is_empty(),
            "commit_op must atomically overwrite and heal same-length corrupted view files: {:?}",
            healed.findings
        );
    }
}
