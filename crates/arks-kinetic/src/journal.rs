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
use crate::format::{ensure_kinetic_layout, journal_heads_dir, journal_ops_dir, journal_views_dir};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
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

/// Immutable Operation node inside `.git/arks/v2/journal/ops/<op_id>.json`.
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

/// Lock-free MVCC Operation Journal rooted at `$GIT_COMMON_DIR/arks/v2/journal/`.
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
        let exact = journal_ops_dir(&self.common_dir).join(format!("{norm}.json"));
        if exact.is_file() {
            return Ok(norm);
        }
        let mut matches = Vec::new();
        for entry in fs::read_dir(journal_ops_dir(&self.common_dir))? {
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

    /// Bounded Journal GC (`arks maintenance gc-journal`): retains the latest
    /// `retain_count` operations (converting the cutoff node into a self-contained
    /// checkpoint root) and prunes unreachable historical ops and views.
    pub fn gc_journal(&self, retain_count: usize) -> Result<GcJournalReport, KineticError> {
        let retain_count = retain_count.max(1);
        let heads = self.head_op_ids()?;
        if heads.is_empty() {
            return Ok(GcJournalReport {
                retained_ops: 0,
                pruned_ops: 0,
                pruned_views: 0,
                checkpoint_op_id: None,
            });
        }

        // Collect all operations ordered newest-first.
        let ordered = self.op_log(0)?;
        if ordered.len() <= retain_count {
            return Ok(GcJournalReport {
                retained_ops: ordered.len(),
                pruned_ops: 0,
                pruned_views: 0,
                checkpoint_op_id: None,
            });
        }

        let kept: BTreeSet<String> = ordered
            .iter()
            .take(retain_count)
            .map(|o| o.op_id.clone())
            .collect();
        let mut kept_views: BTreeSet<String> = BTreeSet::new();
        let mut checkpoint_op_id = None;

        // Rewrite boundary ops whose parents were pruned so they become clean checkpoints.
        for op in ordered.iter().take(retain_count) {
            kept_views.insert(op.view_id.clone());
            let pruned_any_parent = op.parent_ops.iter().any(|p| !kept.contains(p));
            if pruned_any_parent {
                let mut updated = op.clone();
                updated.parent_ops.retain(|p| kept.contains(p));
                updated.is_checkpoint = true;
                let path =
                    journal_ops_dir(&self.common_dir).join(format!("{}.json", updated.op_id));
                let bytes = serde_json::to_vec(&updated)?;
                write_atomic(&path, &bytes)?;
                checkpoint_op_id = Some(updated.op_id);
            }
        }

        // Prune unreachable op files.
        let mut pruned_ops = 0usize;
        for entry in fs::read_dir(journal_ops_dir(&self.common_dir))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".json") {
                if !kept.contains(stem) {
                    remove_file_if_exists(&entry.path())?;
                    pruned_ops += 1;
                }
            }
        }

        // Prune unreachable view files.
        let mut pruned_views = 0usize;
        for entry in fs::read_dir(journal_views_dir(&self.common_dir))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".json") {
                if !kept_views.contains(stem) {
                    remove_file_if_exists(&entry.path())?;
                    pruned_views += 1;
                }
            }
        }

        Ok(GcJournalReport {
            retained_ops: kept.len(),
            pruned_ops,
            pruned_views,
            checkpoint_op_id,
        })
    }
}
