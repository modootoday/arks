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
    now_ms, remove_file_if_exists, sha256_hex, write_atomic, write_content_addressed,
};
use crate::error::KineticError;
use crate::format::{
    ensure_kinetic_layout, journal_dir, journal_heads_dir, journal_ops_dir, journal_views_dir,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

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

/// Lock-free MVCC Operation Journal rooted at `$GIT_COMMON_DIR/arks/kinetic/journal/`.
#[derive(Debug, Clone)]
pub struct OperationJournal {
    common_dir: PathBuf,
}

impl OperationJournal {
    pub fn open(common_dir: impl AsRef<Path>) -> Result<Self, KineticError> {
        let common_dir = common_dir.as_ref().to_path_buf();
        ensure_kinetic_layout(&common_dir)?;
        Ok(Self { common_dir })
    }

    /// Open an existing `OperationJournal` strictly read-only without creating any directories or files.
    pub fn open_readonly(common_dir: impl AsRef<Path>) -> Result<Self, KineticError> {
        Ok(Self {
            common_dir: common_dir.as_ref().to_path_buf(),
        })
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

    /// Read an immutable `Operation` by full ID or unambiguous prefix.
    pub fn load_op(&self, op_id_or_prefix: &str) -> Result<Operation, KineticError> {
        let full = self.resolve_op_id(op_id_or_prefix)?;
        let path = journal_ops_dir(&self.common_dir).join(format!("{full}.json"));
        let bytes = fs::read(&path)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Resolve a full op ID or unique hex prefix against `journal/ops/`.
    pub fn resolve_op_id(&self, prefix: &str) -> Result<String, KineticError> {
        let norm = prefix.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return Err(KineticError::InvalidOp("empty op id".into()));
        }
        let ops_dir = journal_ops_dir(&self.common_dir);
        let exact = ops_dir.join(format!("{norm}.json"));
        if exact.is_file() {
            return Ok(norm);
        }
        if !ops_dir.is_dir() {
            return Err(KineticError::NotFound(format!("operation `{prefix}`")));
        }
        let mut matches = Vec::new();
        for entry in fs::read_dir(&ops_dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".json") {
                if stem.starts_with(&norm) {
                    matches.push(stem.to_string());
                }
            }
        }
        match matches.len() {
            0 => Err(KineticError::NotFound(format!("operation `{prefix}`"))),
            1 => Ok(matches.remove(0)),
            n => Err(KineticError::AmbiguousPrefix {
                prefix: prefix.to_string(),
                matches: n,
            }),
        }
    }

    /// Read an immutable `RepoView` by view SHA-256 ID.
    pub fn load_view(&self, view_id: &str) -> Result<RepoView, KineticError> {
        let path = journal_views_dir(&self.common_dir).join(format!("{view_id}.json"));
        let bytes = fs::read(&path)?;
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
        parent_ops.sort();
        parent_ops.dedup();

        let _inflight = InflightCommitGuard::acquire(&journal_dir(&self.common_dir))?;

        let view_bytes = serde_json::to_vec(view)?;
        let view_id = sha256_hex(&view_bytes);
        write_content_addressed(
            &journal_views_dir(&self.common_dir),
            &view_id,
            "json",
            &view_bytes,
        )?;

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
            view_id,
            timestamp_ms: body.timestamp_ms,
            actor,
            workspace_id,
            command,
            description,
            is_checkpoint,
        };
        let op_bytes = serde_json::to_vec(&op)?;
        write_content_addressed(
            &journal_ops_dir(&self.common_dir),
            &op_id,
            "json",
            &op_bytes,
        )?;

        // Publish new head first, then unlink superseded parent heads (lock-free).
        let heads_dir = journal_heads_dir(&self.common_dir);
        write_atomic(&heads_dir.join(&op_id), format!("{op_id}\n").as_bytes())?;
        for parent in &parent_ops {
            if parent != &op_id {
                remove_file_if_exists(&heads_dir.join(parent))?;
            }
        }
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
            if let Ok(op) = self.load_op(&cur) {
                for p in op.parent_ops {
                    queue.push_back(p);
                }
            }
        }
        Ok(None)
    }

    fn ancestors_bfs(&self, start: &str) -> Result<BTreeSet<String>, KineticError> {
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        queue.push_back(start.to_string());
        while let Some(cur) = queue.pop_front() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            if let Ok(op) = self.load_op(&cur) {
                for p in op.parent_ops {
                    queue.push_back(p);
                }
            }
        }
        Ok(visited)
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
            if let Ok(op) = self.load_op(&id) {
                for p in &op.parent_ops {
                    queue.push_back(p.clone());
                }
                ops.push(op);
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
    /// wall-clock skew plus the newest reachable ops up to `retain_count`, and prunes ONLY
    /// ops/views strictly outside the retained set.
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

        // Step 1: Snapshot candidate ops/views BEFORE draining inflight writers.
        // Any commit starting after Step 2 will write files outside these sets and
        // will never be touched by this GC pass.
        let ops_dir = journal_ops_dir(&self.common_dir);
        let views_dir = journal_views_dir(&self.common_dir);
        let candidate_ops = collect_json_stems(&ops_dir)?;
        let candidate_views = collect_json_stems(&views_dir)?;

        // Step 2: Drain any lock-free `commit_op` already in flight so its head is
        // visible in `heads/` before we compute the retained set.
        drain_inflight_commits(&jdir)?;

        let heads = self.head_op_ids()?;
        if heads.is_empty() {
            return Ok(GcJournalReport {
                retained_ops: 0,
                pruned_ops: 0,
                pruned_views: 0,
                checkpoint_op_id: None,
            });
        }

        let mut kept: BTreeSet<String> = BTreeSet::new();
        let mut kept_ops: Vec<Operation> = Vec::new();
        let mut frontier: BinaryHeap<(u64, String)> = BinaryHeap::new();
        let mut queued: BTreeSet<String> = BTreeSet::new();

        // Always retain EVERY active head regardless of timestamp skew.
        for head_id in &heads {
            if let Ok(op) = self.load_op(head_id) {
                if kept.insert(op.op_id.clone()) {
                    for parent_id in &op.parent_ops {
                        if queued.insert(parent_id.clone()) {
                            if let Ok(p_op) = self.load_op(parent_id) {
                                frontier.push((p_op.timestamp_ms, p_op.op_id));
                            }
                        }
                    }
                    kept_ops.push(op);
                }
            }
        }

        // Expand outward from heads preferring newest reachable ops so the retained set
        // stays connected and matches reverse-chronological retention up to `retain_count`.
        while kept.len() < retain_count {
            let Some((_, next_id)) = frontier.pop() else {
                break;
            };
            if kept.contains(&next_id) {
                continue;
            }
            if let Ok(op) = self.load_op(&next_id) {
                if kept.insert(op.op_id.clone()) {
                    for parent_id in &op.parent_ops {
                        if !kept.contains(parent_id) && queued.insert(parent_id.clone()) {
                            if let Ok(p_op) = self.load_op(parent_id) {
                                frontier.push((p_op.timestamp_ms, p_op.op_id));
                            }
                        }
                    }
                    kept_ops.push(op);
                }
            }
        }

        // Re-check live heads right before pruning so any concurrent lock-free commit_op
        // landing during GC is never pruned.
        for live_head in self.head_op_ids()? {
            if !kept.contains(&live_head) {
                if let Ok(op) = self.load_op(&live_head) {
                    if kept.insert(op.op_id.clone()) {
                        kept_ops.push(op);
                    }
                } else {
                    kept.insert(live_head);
                }
            }
        }

        let mut kept_views: BTreeSet<String> = BTreeSet::new();
        for op in &kept_ops {
            kept_views.insert(op.view_id.clone());
        }

        // Prune ONLY pre-snapshotted ops strictly outside `kept` (never mutate retained op JSONs).
        let mut pruned_ops = 0usize;
        let mut pruned_op_ids: BTreeSet<String> = BTreeSet::new();
        for (stem, path) in candidate_ops {
            if !kept.contains(&stem) {
                remove_file_if_exists(&path)?;
                pruned_op_ids.insert(stem);
                pruned_ops += 1;
            }
        }

        // Prune ONLY pre-snapshotted views strictly outside `kept_views`.
        let mut pruned_views = 0usize;
        for (stem, path) in candidate_views {
            if !kept_views.contains(&stem) {
                remove_file_if_exists(&path)?;
                pruned_views += 1;
            }
        }

        // Report the logical cutoff boundary op without rewriting its immutable JSON.
        let checkpoint_op_id = if pruned_ops > 0 {
            kept_ops
                .iter()
                .filter(|op| {
                    op.parent_ops
                        .iter()
                        .any(|p| pruned_op_ids.contains(p) || !kept.contains(p))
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
            retained_ops: kept.len(),
            pruned_ops,
            pruned_views,
            checkpoint_op_id,
        })
    }

    /// Scan all surviving `RepoView` snapshots in `journal/views/` and collect every
    /// referenced Git commit OID hex across `refs`, `workspaces`, `visible_heads`,
    /// `change_index`, and `head_oid`.
    pub fn collect_retained_commit_oids(&self) -> Result<BTreeSet<String>, KineticError> {
        let mut oids = BTreeSet::new();
        let views_dir = journal_views_dir(&self.common_dir);
        if !views_dir.is_dir() {
            return Ok(oids);
        }
        for entry in fs::read_dir(&views_dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") || name.starts_with('.') || name.ends_with(".tmp") {
                continue;
            }
            let bytes = fs::read(entry.path())?;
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

const STALE_LOCK_SECS: u64 = 30;
static INFLIGHT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn collect_json_stems(dir: &Path) -> Result<Vec<(String, PathBuf)>, KineticError> {
    let mut out = Vec::new();
    if !dir.is_dir() {
        return Ok(out);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".tmp") {
            continue;
        }
        if let Some(stem) = name.strip_suffix(".json") {
            out.push((stem.to_string(), entry.path()));
        }
    }
    Ok(out)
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

fn drain_inflight_commits(jdir: &Path) -> Result<(), KineticError> {
    let inflight_dir = jdir.join("inflight");
    if !inflight_dir.is_dir() {
        return Ok(());
    }
    let mut tracked: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(&inflight_dir)? {
        let entry = entry?;
        let path = entry.path();
        if is_file_stale(&path) {
            let _ = fs::remove_file(&path);
        } else {
            tracked.push(path);
        }
    }
    if tracked.is_empty() {
        return Ok(());
    }
    for _ in 0..250 {
        tracked.retain(|p| p.exists() && !is_file_stale(p));
        if tracked.is_empty() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    Ok(())
}

struct InflightCommitGuard {
    path: PathBuf,
}

impl InflightCommitGuard {
    fn acquire(jdir: &Path) -> Result<Self, KineticError> {
        let dir = jdir.join("inflight");
        fs::create_dir_all(&dir)?;
        let seq = INFLIGHT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("p{}-s{}-t{}", std::process::id(), seq, now_ms()));
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        let _ = writeln!(f, "pid={}", std::process::id());
        Ok(Self { path })
    }
}

impl Drop for InflightCommitGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct GcLockGuard {
    path: PathBuf,
}

impl GcLockGuard {
    fn acquire(path: &Path) -> Result<Self, KineticError> {
        for attempt in 0..200u64 {
            match OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "pid={}", std::process::id());
                    return Ok(Self {
                        path: path.to_path_buf(),
                    });
                }
                Err(err)
                    if err.kind() == std::io::ErrorKind::AlreadyExists
                        || (cfg!(windows)
                            && err.kind() == std::io::ErrorKind::PermissionDenied) =>
                {
                    if err.kind() == std::io::ErrorKind::AlreadyExists && is_file_stale(path) {
                        let _ = fs::remove_file(path);
                        continue;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5 + (attempt % 10)));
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
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::kinetic_root;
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

        // Inject a concurrent head with heavily skewed old wall-clock timestamp (ts = 1).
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
            let p = ops_dir.join(format!("{}.json", op.op_id));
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

        // Every surviving op file must remain byte-for-byte identical (zero in-place mutation).
        for entry in fs::read_dir(&ops_dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".json") {
                let after = fs::read(entry.path()).unwrap();
                assert_eq!(
                    before_bytes.get(stem).map(Vec::as_slice),
                    Some(after.as_slice()),
                    "gc_journal mutated op file {stem} in place!"
                );
            }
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
}
