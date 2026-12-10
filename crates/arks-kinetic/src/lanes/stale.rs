//! Lane state left stale by stock Git commands: owned new files that were removed
//! before they were committed, and a deleted `refs/arks/lanes/<name>`.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.10.

use crate::absorb::flatten_tree_with_mode;
use crate::error::KineticError;
use crate::lanes::projection::{WorkingTreeState, commit_tree_oid, oid_kind_for};
use crate::lanes::store::{acquire_lane_scoped_lock, load_lane};
use crate::lanes::{LaneRecord, lane_ref_name};
use arks_object::TreeMode;
use arks_oid::Oid;
use arks_refs::RefsError;
use arks_repo::Repository;
use std::collections::BTreeMap;

/// Owned files of `lane` that exist in none of: the working tree, the composite
/// committed tree (`comp_flat`), and the tree of the lane head.
///
/// A path absent from the working tree but present in one of those trees is a
/// deletion, not a vanished file.
pub(crate) fn vanished_owned_files(
    repo: &Repository,
    lane: &LaneRecord,
    comp_flat: &BTreeMap<String, (TreeMode, Oid)>,
    wt: &WorkingTreeState,
) -> Result<Vec<String>, KineticError> {
    let candidates: Vec<&String> = lane
        .owned_files
        .iter()
        .filter(|p| !wt.wt_files.contains_key(*p) && !comp_flat.contains_key(*p))
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let head_oid = Oid::from_hex(&lane.head_commit_oid)?;
    let head_tree = commit_tree_oid(repo, &head_oid)?;
    let head_flat = flatten_tree_with_mode(repo, oid_kind_for(repo), head_tree)?;
    Ok(candidates
        .into_iter()
        .filter(|p| !head_flat.contains_key(*p))
        .cloned()
        .collect())
}

/// Remove the vanished owned files from `lane` and return them.
pub(crate) fn drop_vanished_owned_files(
    repo: &Repository,
    lane: &mut LaneRecord,
    comp_flat: &BTreeMap<String, (TreeMode, Oid)>,
    wt: &WorkingTreeState,
) -> Result<Vec<String>, KineticError> {
    let vanished = vanished_owned_files(repo, lane, comp_flat, wt)?;
    if !vanished.is_empty() {
        lane.owned_files.retain(|f| !vanished.contains(f));
    }
    Ok(vanished)
}

/// Refusal for a lane commit that has nothing to commit.
pub(crate) fn nothing_to_commit(lane_name: &str, vanished: &[String]) -> KineticError {
    if vanished.is_empty() {
        return KineticError::InvalidOp(format!(
            "lane `{lane_name}` has no owned files or hunks to commit"
        ));
    }
    KineticError::InvalidOp(format!(
        "nothing to commit: lane `{lane_name}` owns only new file(s) that no longer exist in the working tree ({}); run `arks lane repair {lane_name}` to drop them",
        vanished.join(", ")
    ))
}

/// Whether `lane` is expected to have `refs/arks/lanes/<name>` (it has committed at
/// least once) and that ref does not exist.
pub fn lane_ref_missing(repo: &Repository, lane: &LaneRecord) -> bool {
    lane.head_commit_oid != lane.base_commit_oid
        && matches!(
            repo.refs().read(&lane_ref_name(&lane.name)),
            Err(RefsError::NotFound(_))
        )
}

/// Recreate a missing `refs/arks/lanes/<name>` at the lane head. Returns the restored
/// head when the ref was written.
///
/// Takes the lane lock; the caller holds the worktree lock. Never moves an existing
/// ref, and leaves the lane alone when its head commit is not in the object store.
pub(crate) fn restore_missing_lane_ref(
    repo: &mut Repository,
    lane_name: &str,
) -> Result<Option<Oid>, KineticError> {
    let _lane_lock = acquire_lane_scoped_lock(repo.common_dir(), lane_name, "lane repair")?;
    let live = load_lane(repo.common_dir(), lane_name)?;
    if !lane_ref_missing(repo, &live) {
        return Ok(None);
    }
    let head = Oid::from_hex(&live.head_commit_oid)?;
    if repo.get_object(&head).is_err() {
        return Ok(None);
    }
    repo.refs_mut()
        .update(&lane_ref_name(lane_name), &head, None)?;
    Ok(Some(head))
}
