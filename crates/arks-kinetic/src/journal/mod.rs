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

mod gc;
mod integrity;

use crate::atomic::{
    now_ms, read_file_if_exists_retrying, remove_file_if_exists, sha256_hex, write_atomic,
    write_atomic_nosync, write_content_addressed_sharded,
};
use crate::error::KineticError;
use crate::format::{
    ensure_kinetic_layout, is_two_hex_dir_name, journal_dir, journal_heads_dir, journal_ops_dir,
    journal_views_dir, resolve_object_path,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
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

/// Remote tracking metadata for a Kinetic bookmark inside `RepoView`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BookmarkTrackView {
    pub remote: String,
    pub merge: String,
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
    /// Bookmark short name (without `refs/heads/`) -> tracked `ChangeUid` (base32).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bookmark_changes: BTreeMap<String, String>,
    /// Bookmark short name -> remote tracking configuration (`remote` and `merge` ref).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bookmark_tracking: BTreeMap<String, BookmarkTrackView>,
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

        let lease_epoch =
            merge_lease_epochs(base.lease_epoch, side1.lease_epoch, side2.lease_epoch);
        let bookmark_changes = merge_map_three_way(
            &base.bookmark_changes,
            &side1.bookmark_changes,
            &side2.bookmark_changes,
        );
        let bookmark_tracking = merge_map_three_way(
            &base.bookmark_tracking,
            &side1.bookmark_tracking,
            &side2.bookmark_tracking,
        );

        Self {
            head_ref,
            head_oid,
            refs,
            workspaces,
            change_index,
            visible_heads,
            lease_epoch,
            bookmark_changes,
            bookmark_tracking,
        }
    }
}

fn merge_map_three_way<V: Clone + Eq + Ord>(
    base: &BTreeMap<String, V>,
    s1: &BTreeMap<String, V>,
    s2: &BTreeMap<String, V>,
) -> BTreeMap<String, V> {
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(base.keys());
    keys.extend(s1.keys());
    keys.extend(s2.keys());
    let mut out = BTreeMap::new();
    for k in keys {
        let b_val = base.get(k);
        let s1_val = s1.get(k);
        let s2_val = s2.get(k);
        let merged = if s1_val == s2_val {
            s1_val.cloned()
        } else if s1_val == b_val {
            s2_val.cloned()
        } else if s2_val == b_val {
            s1_val.cloned()
        } else {
            match (s1_val, s2_val) {
                (Some(a), Some(b)) => Some(a.max(b).clone()),
                (Some(a), None) => Some(a.clone()),
                (None, Some(b)) => Some(b.clone()),
                (None, None) => None,
            }
        };
        if let Some(val) = merged {
            out.insert(k.clone(), val);
        }
    }
    out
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

/// Sorts `ops` by time, the newest first, but keeps every operation before its parents.
/// Two operations can carry the same millisecond, and a clock can be set back.
fn children_first(ops: Vec<Operation>) -> Vec<Operation> {
    let mut children: BTreeMap<String, usize> = BTreeMap::new();
    for op in &ops {
        for parent in op.parent_ops.iter().collect::<BTreeSet<_>>() {
            *children.entry(parent.clone()).or_default() += 1;
        }
    }
    let mut waiting: BTreeMap<String, Operation> = BTreeMap::new();
    let mut ready = BTreeMap::new();
    for op in ops {
        if children.contains_key(&op.op_id) {
            waiting.insert(op.op_id.clone(), op);
        } else {
            ready.insert((op.timestamp_ms, op.op_id.clone()), op);
        }
    }
    let mut sorted = Vec::with_capacity(ready.len() + waiting.len());
    while let Some((_, op)) = ready.pop_last() {
        for parent in op.parent_ops.iter().collect::<BTreeSet<_>>() {
            let Some(left) = children.get_mut(parent) else {
                continue;
            };
            *left -= 1;
            if *left == 0
                && let Some(parent) = waiting.remove(parent)
            {
                ready.insert((parent.timestamp_ms, parent.op_id.clone()), parent);
            }
        }
        sorted.push(op);
    }
    sorted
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

    pub(crate) fn load_op_exact(&self, full_op_id: &str) -> Result<Operation, KineticError> {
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

    /// The operations from the heads down, the newest first (up to `limit`).
    /// An operation never comes after one of its parents, whatever the clock said.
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
        let mut ops = children_first(ops);
        if limit > 0 && ops.len() > limit {
            ops.truncate(limit);
        }
        Ok(ops)
    }

    fn ancestor_by_steps_checked(
        &self,
        steps: usize,
        reject_diverged_heads: bool,
    ) -> Result<(Vec<String>, Operation), KineticError> {
        if steps == 0 {
            return Err(KineticError::InvalidOp("undo steps must be >= 1".into()));
        }
        let heads = self.head_op_ids()?;
        if reject_diverged_heads && heads.len() > 1 {
            let prefixes: Vec<&str> = heads.iter().map(|h| &h[..12.min(h.len())]).collect();
            return Err(KineticError::InvalidOp(format!(
                "operation journal has {} unconverged heads ({}); run `arks converge` first or restore an explicit op via `arks op restore <op-id>`",
                heads.len(),
                prefixes.join(", ")
            )));
        }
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
            cur = match self.load_op(&parent_id) {
                Ok(op) => op,
                // The parent is named but no longer stored: the journal was compacted.
                // Stays `NotFound`: callers that race a compaction treat it as transient.
                Err(KineticError::NotFound(_)) => {
                    return Err(KineticError::NotFound(format!(
                        "nothing left to undo: the operation before {} is no longer in the journal (it was compacted, for example by `arks kinetic gc-journal`)",
                        &cur.op_id[..cur.op_id.len().min(12)]
                    )));
                }
                Err(e) => return Err(e),
            };
        }
        Ok((heads, cur))
    }

    fn preview_undo_checked(
        &self,
        steps: usize,
        reject_diverged_heads: bool,
    ) -> Result<UndoPreview, KineticError> {
        let (_, target_op) = self.ancestor_by_steps_checked(steps, reject_diverged_heads)?;
        let (heads, cur_view) = self.current_view()?;
        if reject_diverged_heads && heads.len() > 1 {
            let prefixes: Vec<&str> = heads.iter().map(|h| &h[..12.min(h.len())]).collect();
            return Err(KineticError::InvalidOp(format!(
                "operation journal has {} unconverged heads ({}); run `arks converge` first or restore an explicit op via `arks op restore <op-id>`",
                heads.len(),
                prefixes.join(", ")
            )));
        }
        let current_op_id = heads
            .last()
            .cloned()
            .ok_or_else(|| KineticError::NotFound("operation journal is empty".into()))?;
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

    /// Preview what `undo(steps)` would change without mutating repository state.
    pub fn preview_undo(&self, steps: usize) -> Result<UndoPreview, KineticError> {
        self.preview_undo_checked(steps, false)
    }

    /// Preview what `undo_strict(steps)` would change, rejecting unconverged `heads.len() > 1`.
    pub fn preview_undo_strict(&self, steps: usize) -> Result<UndoPreview, KineticError> {
        self.preview_undo_checked(steps, true)
    }

    fn undo_checked(
        &self,
        steps: usize,
        actor: impl Into<String>,
        workspace_id: impl Into<String>,
        reject_diverged_heads: bool,
    ) -> Result<(Operation, RepoView), KineticError> {
        let (heads, target_op) = self.ancestor_by_steps_checked(steps, reject_diverged_heads)?;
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

    /// Undo `steps` operations by appending a new operation restoring that view.
    pub fn undo(
        &self,
        steps: usize,
        actor: impl Into<String>,
        workspace_id: impl Into<String>,
    ) -> Result<(Operation, RepoView), KineticError> {
        self.undo_checked(steps, actor, workspace_id, false)
    }

    /// Strictly undo `steps` operations, failing closed whenever >1 unconverged journal head exists.
    pub fn undo_strict(
        &self,
        steps: usize,
        actor: impl Into<String>,
        workspace_id: impl Into<String>,
    ) -> Result<(Operation, RepoView), KineticError> {
        self.undo_checked(steps, actor, workspace_id, true)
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
}

const JOURNAL_SUBDIRS: [&str; 5] = ["heads", "ops", "views", "pins", "inflight"];
static PIN_SEQ: AtomicU64 = AtomicU64::new(0);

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

/// Strictly advance a monotonic lease epoch, failing closed (`None`) at `u64::MAX`
/// so epoch counters never wrap or regress.
pub fn advance_lease_epoch(prev_epoch: u64) -> Option<u64> {
    prev_epoch.checked_add(1)
}

/// Commutative, associative, idempotent 3-way monotonic join of lease epochs.
pub fn merge_lease_epochs(base_epoch: u64, side1_epoch: u64, side2_epoch: u64) -> u64 {
    base_epoch.max(side1_epoch).max(side2_epoch)
}

/// Pure bounded retention bitmask mirroring `OperationJournal::gc_journal` Steps 3-5:
/// 1. Every active head bit in `active_heads_mask` is unconditionally retained.
/// 2. Every live writer pin root in `pinned_ops_mask` is unconditionally retained.
/// 3. Remaining candidate slots (ordered newest-first, `0..candidate_count.min(64)`)
///    fill up to `retain_budget.max(1)` without ever dropping a head or pinned root.
pub fn compute_retained_op_mask(
    candidate_count: usize,
    active_heads_mask: u64,
    pinned_ops_mask: u64,
    retain_budget: usize,
) -> u64 {
    let count = candidate_count.min(64);
    let valid_mask = if count == 64 {
        u64::MAX
    } else {
        (1u64 << count) - 1
    };
    let mut retained = (active_heads_mask | pinned_ops_mask) & valid_mask;
    let budget = retain_budget.max(1);
    for idx in 0..count {
        if (retained.count_ones() as usize) >= budget {
            break;
        }
        retained |= 1u64 << idx;
    }
    retained
}

/// Pure predicate checking both K-Journal safety invariants simultaneously:
/// 1. Monotonic epoch advancement never wraps or regresses (fails closed at `u64::MAX`).
/// 2. Every active head and live writer pin is retained regardless of `retain_budget`.
pub fn retention_preserves_pinned_and_monotonic(
    prev_epoch: u64,
    candidate_count: usize,
    active_heads_mask: u64,
    pinned_ops_mask: u64,
    retain_budget: usize,
) -> bool {
    let epoch_ok = match advance_lease_epoch(prev_epoch) {
        Some(next) => next > prev_epoch,
        None => prev_epoch == u64::MAX,
    };
    let count = candidate_count.min(64);
    let valid_mask = if count == 64 {
        u64::MAX
    } else {
        (1u64 << count) - 1
    };
    let required = (active_heads_mask | pinned_ops_mask) & valid_mask;
    let retained = compute_retained_op_mask(
        candidate_count,
        active_heads_mask,
        pinned_ops_mask,
        retain_budget,
    );
    let pruned = valid_mask & !retained;
    let non_empty_ok = count == 0 || retained != 0;
    epoch_ok
        && (retained & required) == required
        && (pruned & required) == 0
        && (retained & !valid_mask) == 0
        && non_empty_ok
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod invariant_proof_tests {
    use super::*;

    #[test]
    fn kjournal_pin_epoch_monotonicity_invariant() {
        // 1. Strict epoch advancement and saturation fail-closed at u64::MAX.
        let sample_epochs = [0u64, 1, 7, 42, u64::from(u32::MAX), u64::MAX - 1, u64::MAX];
        for &prev in &sample_epochs {
            match advance_lease_epoch(prev) {
                Some(next) => assert!(next > prev),
                None => assert_eq!(prev, u64::MAX),
            }
            assert_eq!(merge_lease_epochs(prev, prev, prev), prev);
        }

        // 2. Commutativity, associativity, and monotonicity of 3-way epoch merge.
        for &b in &sample_epochs {
            for &s1 in &sample_epochs {
                for &s2 in &sample_epochs {
                    let j12 = merge_lease_epochs(b, s1, s2);
                    let j21 = merge_lease_epochs(b, s2, s1);
                    assert_eq!(j12, j21);
                    assert!(j12 >= b && j12 >= s1 && j12 >= s2);
                }
            }
        }

        // Verify RepoView::merge_three_way preserves monotonic lease_epoch.
        let v_base = RepoView {
            lease_epoch: 10,
            ..RepoView::default()
        };
        let v_s1 = RepoView {
            lease_epoch: 25,
            ..RepoView::default()
        };
        let v_s2 = RepoView {
            lease_epoch: 19,
            ..RepoView::default()
        };
        let merged = RepoView::merge_three_way(&v_base, &v_s1, &v_s2);
        assert_eq!(merged.lease_epoch, 25);

        // 3. Exhaustive check over bounded candidate/head/pin masks and budgets (including 0).
        let budgets = [0usize, 1, 2, 3, 5, 64, usize::MAX];
        for count in 0..=5usize {
            let valid_mask = (1u64 << count) - 1;
            for heads_mask in 0u64..32 {
                for pins_mask in 0u64..32 {
                    let required = (heads_mask | pins_mask) & valid_mask;
                    for &budget in &budgets {
                        let retained =
                            compute_retained_op_mask(count, heads_mask, pins_mask, budget);
                        assert_eq!(retained & required, required);
                        assert_eq!(retained & !valid_mask, 0);
                        assert!(retention_preserves_pinned_and_monotonic(
                            u64::MAX - 1,
                            count,
                            heads_mask,
                            pins_mask,
                            budget,
                        ));
                    }
                }
            }
        }

        // 4. Full 64-slot and oversized candidate_count (>64) saturation boundary checks.
        assert!(retention_preserves_pinned_and_monotonic(
            u64::MAX,
            64,
            1u64 << 63,
            1u64 << 31,
            0,
        ));
        assert!(retention_preserves_pinned_and_monotonic(
            0,
            128,
            u64::MAX,
            u64::MAX,
            1,
        ));
    }

    #[test]
    fn undo_strict_rejects_unconverged_heads_until_converged() {
        let tmp = tempfile::TempDir::new().unwrap();
        let journal = OperationJournal::open(tmp.path()).unwrap();
        let base_view = RepoView::default();
        let root = journal
            .commit_op(Vec::new(), &base_view, "a", "ws", vec![], "root")
            .unwrap();

        let v1 = RepoView {
            lease_epoch: 2,
            ..Default::default()
        };
        journal
            .commit_op(vec![root.op_id.clone()], &v1, "a", "ws1", vec![], "op1")
            .unwrap();

        let v2 = RepoView {
            lease_epoch: 3,
            ..Default::default()
        };
        journal
            .commit_op(vec![root.op_id.clone()], &v2, "b", "ws2", vec![], "op2")
            .unwrap();

        assert_eq!(journal.head_op_ids().unwrap().len(), 2);
        let prev_err = journal.preview_undo_strict(1).unwrap_err();
        assert!(prev_err.to_string().contains("unconverged heads"));
        let undo_err = journal.undo_strict(1, "a", "ws").unwrap_err();
        assert!(undo_err.to_string().contains("unconverged heads"));

        journal.converge_heads("a", "ws").unwrap().unwrap();
        assert_eq!(journal.head_op_ids().unwrap().len(), 1);
        journal.preview_undo_strict(1).unwrap();
        journal.undo_strict(1, "a", "ws").unwrap();
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(8)]
    fn kani_kjournal_pin_epoch_monotonicity() {
        let prev_epoch: u64 = kani::any();
        let base_epoch: u64 = kani::any();
        let side1_epoch: u64 = kani::any();
        let side2_epoch: u64 = kani::any();
        let candidate_count: usize = kani::any();
        let active_heads_mask: u64 = kani::any();
        let pinned_ops_mask: u64 = kani::any();
        let retain_budget: usize = kani::any();

        kani::assume(candidate_count <= 6);

        // 1. Strict epoch advancement never wraps or regresses (fails closed at u64::MAX).
        match advance_lease_epoch(prev_epoch) {
            Some(next) => assert!(next > prev_epoch),
            None => assert_eq!(prev_epoch, u64::MAX),
        }

        // 2. 3-way CRDT lease epoch join is commutative, idempotent, and monotonic.
        let joined_12 = merge_lease_epochs(base_epoch, side1_epoch, side2_epoch);
        let joined_21 = merge_lease_epochs(base_epoch, side2_epoch, side1_epoch);
        assert_eq!(joined_12, joined_21);
        assert!(joined_12 >= base_epoch);
        assert!(joined_12 >= side1_epoch);
        assert!(joined_12 >= side2_epoch);
        assert_eq!(
            merge_lease_epochs(prev_epoch, prev_epoch, prev_epoch),
            prev_epoch
        );

        // 3. Retention NEVER prunes any active head or live writer pin regardless of budget.
        let retained = compute_retained_op_mask(
            candidate_count,
            active_heads_mask,
            pinned_ops_mask,
            retain_budget,
        );
        let valid_mask = (1u64 << candidate_count) - 1;
        let required_roots = (active_heads_mask | pinned_ops_mask) & valid_mask;
        let pruned = valid_mask & !retained;

        assert_eq!(retained & required_roots, required_roots);
        assert_eq!(pruned & required_roots, 0);
        assert_eq!(retained & !valid_mask, 0);
        if candidate_count > 0 {
            assert!(retained.count_ones() >= 1);
        }
        assert!(retention_preserves_pinned_and_monotonic(
            prev_epoch,
            candidate_count,
            active_heads_mask,
            pinned_ops_mask,
            retain_budget,
        ));
    }
}
