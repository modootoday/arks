//! Landed-lane detection and `arks lane retire`.
//!
//! A lane has landed when its commits are contained in the checkout `HEAD`
//! (ancestry) or when `HEAD` already holds the lane's change at every path the lane
//! touched (content, which also recognises upstream squash merges).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.9.

use crate::absorb::flatten_tree_with_mode;
use crate::error::KineticError;
use crate::lanes::anchor::{CLOCK_SKEW_SECS, decode_commit, lane_checkout_behind, reachable_since};
use crate::lanes::ops::ensure_lane_owned_by_worktree;
use crate::lanes::projection::{commit_tree_oid, oid_kind_for};
use crate::lanes::store::{
    acquire_lane_scoped_lock, acquire_worktree_lock, delete_lane as delete_lane_manifest,
    load_lanes_map, save_lane_op_snapshot, validate_lane_name,
};
use crate::lanes::{LaneOpSnapshot, LaneRecord, lane_ref_name, worktree_id_for_repo};
use crate::store::KineticStore;
use arks_oid::Oid;
use arks_repo::Repository;
use serde::{Deserialize, Serialize};

/// Why a lane counts as landed in the checkout `HEAD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaneLandedBy {
    /// The lane head (or its landed base) is an ancestor of `HEAD`.
    Ancestry,
    /// `HEAD` holds the lane's change at every path the lane touched.
    Content,
}

impl LaneLandedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            LaneLandedBy::Ancestry => "ancestry",
            LaneLandedBy::Content => "content",
        }
    }
}

/// Outcome of [`retire_lane_op`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneRetireOutcome {
    pub name: String,
    pub landed_by: LaneLandedBy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_ref: Option<String>,
    pub op_id: String,
}

fn ancestry_landed(repo: &Repository, lane: &LaneRecord, head: &Oid) -> Option<bool> {
    let base = Oid::from_hex(&lane.base_commit_oid).ok()?;
    let lane_head = Oid::from_hex(&lane.head_commit_oid).ok()?;
    if lane_head == base {
        return Some(lane.base_landed && lane_checkout_behind(repo, lane).is_none());
    }
    if lane_head == *head {
        return Some(true);
    }
    let lane_time = decode_commit(repo, &lane_head)?.committer.timestamp;
    let reachable = reachable_since(repo, head, lane_time.saturating_sub(CLOCK_SKEW_SECS))?;
    Some(reachable.contains(&lane_head))
}

fn content_landed(repo: &Repository, lane: &LaneRecord, head: &Oid) -> Option<bool> {
    let base = Oid::from_hex(&lane.base_commit_oid).ok()?;
    let lane_head = Oid::from_hex(&lane.head_commit_oid).ok()?;
    let kind = oid_kind_for(repo);
    let base_tree = commit_tree_oid(repo, &base).ok()?;
    let head_tree = commit_tree_oid(repo, &lane_head).ok()?;
    if base_tree == head_tree {
        return Some(false);
    }
    let base_flat = flatten_tree_with_mode(repo, kind, base_tree).ok()?;
    let lane_flat = flatten_tree_with_mode(repo, kind, head_tree).ok()?;
    let cur_tree = commit_tree_oid(repo, head).ok()?;
    let cur_flat = flatten_tree_with_mode(repo, kind, cur_tree).ok()?;
    let mut changed = false;
    for path in base_flat.keys().chain(lane_flat.keys()) {
        let (b, l) = (base_flat.get(path), lane_flat.get(path));
        if b == l {
            continue;
        }
        changed = true;
        if cur_flat.get(path) != l {
            return Some(false);
        }
    }
    Some(changed)
}

/// Detect whether `lane` has landed in the checkout `HEAD`. Read-only; returns
/// `None` when the lane is not (provably) landed. Ignores pending ownership.
pub fn lane_landed(repo: &Repository, lane: &LaneRecord) -> Option<LaneLandedBy> {
    let head = repo.head_oid().ok()?;
    if ancestry_landed(repo, lane, &head) == Some(true) {
        return Some(LaneLandedBy::Ancestry);
    }
    if content_landed(repo, lane, &head) == Some(true) {
        return Some(LaneLandedBy::Content);
    }
    None
}

/// Remove a landed lane (manifest and `refs/arks/lanes/<name>`) and journal it so
/// `arks undo` restores it. Refuses lanes that have not landed or still own
/// uncommitted files or hunks.
pub fn retire_lane_op(
    repo: &mut Repository,
    kstore: &KineticStore,
    lane_name: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<LaneRetireOutcome, KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _wt_lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane retire")?;
    let _lane_lock = acquire_lane_scoped_lock(repo.common_dir(), lane_name, "lane retire")?;
    let pre_lanes = load_lanes_map(repo.common_dir())?;
    let Some(target) = pre_lanes.get(lane_name).cloned() else {
        return Err(KineticError::NotFound(format!("lane `{lane_name}`")));
    };
    ensure_lane_owned_by_worktree(&target, &cur_wt, "retire")?;
    if !target.owned_files.is_empty() || !target.owned_hunks.is_empty() {
        return Err(KineticError::InvalidOp(format!(
            "cannot retire lane `{lane_name}`: lane still owns uncommitted edits; commit them, unassign them, or use `arks lane delete {lane_name} --force`"
        )));
    }
    let Some(landed_by) = lane_landed(repo, &target) else {
        let head = repo
            .head_oid()
            .map(|h| h.to_hex()[..8].to_string())
            .unwrap_or_else(|_| "unborn".to_string());
        return Err(KineticError::InvalidOp(format!(
            "cannot retire lane `{lane_name}`: its changes have not landed in HEAD ({head}); integrate it first or use `arks lane delete {lane_name} --force`"
        )));
    };

    let (heads, mut view) = kstore.journal().current_view()?;
    let lref = lane_ref_name(lane_name);
    let deleted_ref = if repo.refs().resolve(&lref).is_ok() {
        repo.refs_mut().delete(&lref, None)?;
        Some(lref.clone())
    } else {
        None
    };
    view.refs.remove(&lref);
    delete_lane_manifest(repo.common_dir(), lane_name)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "retire".into(),
            lane_name.into(),
        ],
        format!(
            "retire landed virtual lane `{lane_name}` ({})",
            landed_by.as_str()
        ),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id.clone(),
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;
    Ok(LaneRetireOutcome {
        name: lane_name.to_string(),
        landed_by,
        deleted_ref,
        op_id: op.op_id,
    })
}
