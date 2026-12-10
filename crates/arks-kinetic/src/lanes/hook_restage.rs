//! Adoption of working-tree edits made by a `pre-commit` hook during `arks lane commit`.
//!
//! A hook that rewrites a file and stages it again (a formatter followed by `git add`)
//! leaves edits in the working tree that no lane owns yet. Stock `git commit` commits
//! the re-staged content; a lane commit does the same by handing the hunks the hook
//! produced to the committing lane before the commit tree is built.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Re-staged hook content).

use crate::absorb::flatten_tree_with_mode;
use crate::atomic::now_ms;
use crate::error::KineticError;
use crate::lanes::hunk::hunks_overlap;
use crate::lanes::projection::{
    composite_committed_tree, oid_kind_for, scan_working_tree_with_converter,
};
use crate::lanes::store::{
    acquire_worktree_lock, load_lanes_map, save_lane, save_lane_op_snapshot, validate_lane_name,
};
use crate::lanes::{
    CheckinConvertFn, HunkOwnership, LaneOpSnapshot, LaneRecord, worktree_id_for_repo,
};
use crate::store::KineticStore;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Hunk hashes per path, as returned by [`working_tree_hunk_hashes`].
pub type HunkHashesByPath = BTreeMap<String, BTreeSet<String>>;

fn live_hunks(
    repo: &mut Repository,
    work_tree: &Path,
    lanes: &BTreeMap<String, LaneRecord>,
    cur_wt: &str,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<BTreeMap<String, Vec<HunkOwnership>>, KineticError> {
    let applied: Vec<&LaneRecord> = lanes.values().filter(|l| l.is_applied_in(cur_wt)).collect();
    let comp_tree = composite_committed_tree(repo, &applied)?;
    let base_flat = flatten_tree_with_mode(repo, oid_kind_for(repo), comp_tree)?;
    Ok(scan_working_tree_with_converter(repo, work_tree, &base_flat, checkin_convert)?.file_hunks)
}

/// Hashes of the uncommitted working-tree hunks of `paths`, taken before a hook runs.
pub fn working_tree_hunk_hashes(
    repo: &mut Repository,
    work_tree: &Path,
    paths: &[String],
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<HunkHashesByPath, KineticError> {
    let cur_wt = worktree_id_for_repo(repo);
    let lanes = load_lanes_map(repo.common_dir())?;
    let hunks = live_hunks(repo, work_tree, &lanes, &cur_wt, checkin_convert)?;
    Ok(paths
        .iter()
        .map(|p| {
            let hashes = hunks
                .get(p)
                .map(|list| list.iter().map(|h| h.hunk_hash.clone()).collect())
                .unwrap_or_default();
            (p.clone(), hashes)
        })
        .collect())
}

/// Give `lane_name` the hunks of `paths` that appeared since `before` was taken.
///
/// A hunk that existed before the hook keeps its owner (or stays unassigned). A new
/// hunk that overlaps another applied lane's ownership is an error naming that lane.
/// Paths the lane owns as whole files need no change and are skipped. Returns the
/// paths whose hunk ownership changed.
#[allow(clippy::too_many_arguments)]
pub fn adopt_hook_restaged_hunks(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    lane_name: &str,
    paths: &[String],
    before: &HunkHashesByPath,
    actor: &str,
    workspace_id: &str,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<Vec<String>, KineticError> {
    validate_lane_name(lane_name)?;
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane commit")?;
    let pre_lanes = load_lanes_map(repo.common_dir())?;
    let mut target = pre_lanes
        .get(lane_name)
        .cloned()
        .ok_or_else(|| KineticError::NotFound(format!("lane `{lane_name}`")))?;
    let hunks = live_hunks(repo, work_tree, &pre_lanes, &cur_wt, checkin_convert)?;
    let empty = BTreeSet::new();

    let mut adopted = Vec::new();
    for path in paths {
        if target.owned_files.contains(path) {
            continue;
        }
        let live = hunks.get(path).map(Vec::as_slice).unwrap_or_default();
        let live_hashes: BTreeSet<&str> = live.iter().map(|h| h.hunk_hash.as_str()).collect();
        let known = before.get(path).unwrap_or(&empty);
        let fresh: Vec<&HunkOwnership> = live
            .iter()
            .filter(|h| !known.contains(&h.hunk_hash))
            .collect();
        if fresh.is_empty() {
            continue;
        }
        for hunk in &fresh {
            for other in pre_lanes.values() {
                if other.name == lane_name || !other.is_applied_in(&cur_wt) {
                    continue;
                }
                if other.owned_files.contains(path)
                    || other.owned_hunks.iter().any(|oh| hunks_overlap(oh, hunk))
                {
                    return Err(KineticError::InvalidOp(format!(
                        "pre-commit hook modified `{path}` lines {}..={}, which lane `{}` owns; lane `{lane_name}` cannot commit that change",
                        hunk.base_start,
                        hunk.base_start + hunk.base_count.saturating_sub(1),
                        other.name
                    )));
                }
            }
        }
        // Drop this lane's hunks the hook rewrote, then take the hook's versions.
        target.owned_hunks.retain(|h| {
            h.path != *path
                || (live_hashes.contains(h.hunk_hash.as_str())
                    && !fresh.iter().any(|f| hunks_overlap(h, f)))
        });
        target.owned_hunks.extend(fresh.into_iter().cloned());
        adopted.push(path.clone());
    }
    if adopted.is_empty() {
        return Ok(adopted);
    }
    target.owned_hunks.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.base_start.cmp(&b.base_start))
            .then_with(|| a.hunk_hash.cmp(&b.hunk_hash))
    });
    target.updated_at_ms = now_ms();

    let (heads, view) = kstore.journal().current_view()?;
    save_lane(repo.common_dir(), &target)?;
    let post_lanes = load_lanes_map(repo.common_dir())?;
    let op = kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "lane".into(),
            "commit".into(),
            lane_name.into(),
        ],
        format!("adopt pre-commit hook edits into lane `{lane_name}`"),
    )?;
    save_lane_op_snapshot(
        repo.common_dir(),
        &LaneOpSnapshot {
            op_id: op.op_id,
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    )?;
    Ok(adopted)
}
