//! Committed lane content that a stock Git command removed from the working tree by
//! putting a file back to its `HEAD` content (`git stash`, `git restore`,
//! `git checkout -- <path>`).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.11.

use crate::absorb::{flatten_tree_with_mode, write_flat_tree};
use crate::error::KineticError;
use crate::lanes::projection::{
    WorkingTreeState, WtFileEntry, commit_tree_oid, composite_committed_tree,
    materialize_tree_to_work_tree_against, oid_kind_for, scan_working_tree_with_converter,
};
use crate::lanes::store::{acquire_worktree_lock, load_lanes_map, validate_lane_name};
use crate::lanes::{CheckinConvertFn, LaneRecord, worktree_id_for_repo};
use arks_object::TreeMode;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type FlatTree = BTreeMap<String, (TreeMode, Oid)>;

/// Whether the scanned working-tree entry holds the content of `(mode, oid)`.
fn wt_entry_holds(
    repo: &Repository,
    entry: &WtFileEntry,
    mode: TreeMode,
    oid: &Oid,
) -> Result<bool, KineticError> {
    if mode == TreeMode::Gitlink || entry.mode == TreeMode::Gitlink {
        return Ok(mode == entry.mode && entry.gitlink_oid.as_ref() == Some(oid));
    }
    if (mode == TreeMode::Symlink) != (entry.mode == TreeMode::Symlink) {
        return Ok(false);
    }
    if let Some(clean) = entry.clean_oid {
        return Ok(clean == *oid);
    }
    Ok(entry.bytes == repo.get_object(oid)?.payload)
}

fn head_flat(repo: &Repository) -> Result<Option<FlatTree>, KineticError> {
    let Ok(head) = repo.head_oid() else {
        return Ok(None);
    };
    let tree = commit_tree_oid(repo, &head)?;
    Ok(Some(flatten_tree_with_mode(
        repo,
        oid_kind_for(repo),
        tree,
    )?))
}

/// Paths the lane changed (`base..head`) whose working-tree content is back at the
/// checkout `HEAD` entry while that entry differs from the lane head's.
///
/// `wt` may come from a scan against any base: only its per-path entries are read.
pub(crate) fn reverted_lane_paths(
    repo: &Repository,
    lane: &LaneRecord,
    head_flat: &FlatTree,
    wt: &WorkingTreeState,
) -> Result<Vec<String>, KineticError> {
    if lane.base_commit_oid == lane.head_commit_oid {
        return Ok(Vec::new());
    }
    let oid_kind = oid_kind_for(repo);
    let base_tree = commit_tree_oid(repo, &Oid::from_hex(&lane.base_commit_oid)?)?;
    let lane_tree = commit_tree_oid(repo, &Oid::from_hex(&lane.head_commit_oid)?)?;
    if base_tree == lane_tree {
        return Ok(Vec::new());
    }
    let base = flatten_tree_with_mode(repo, oid_kind, base_tree)?;
    let lane_head = flatten_tree_with_mode(repo, oid_kind, lane_tree)?;
    let changed: BTreeSet<&String> = base
        .keys()
        .chain(lane_head.keys())
        .filter(|p| base.get(*p) != lane_head.get(*p))
        .collect();
    let mut reverted = Vec::new();
    for path in changed {
        let in_head = head_flat.get(path);
        if in_head == lane_head.get(path) {
            continue;
        }
        let back_at_head = match (in_head, wt.wt_files.get(path)) {
            (None, None) => true,
            (Some((mode, oid)), Some(entry)) => wt_entry_holds(repo, entry, *mode, oid)?,
            _ => false,
        };
        if back_at_head {
            reverted.push(path.clone());
        }
    }
    Ok(reverted)
}

/// [`reverted_lane_paths`] against the current checkout `HEAD`; empty on an unborn
/// `HEAD` or for a lane not applied in `cur_wt`.
pub(crate) fn reverted_paths_in_checkout(
    repo: &Repository,
    lane: &LaneRecord,
    cur_wt: &str,
    wt: &WorkingTreeState,
) -> Result<Vec<String>, KineticError> {
    if !lane.is_applied_in(cur_wt) || lane.base_commit_oid == lane.head_commit_oid {
        return Ok(Vec::new());
    }
    let Some(head) = head_flat(repo)? else {
        return Ok(Vec::new());
    };
    reverted_lane_paths(repo, lane, &head, wt)
}

/// One-line text naming the reverted paths and the ways out.
pub(crate) fn reverted_message(lane_name: &str, paths: &[String]) -> String {
    format!(
        "committed content of lane `{lane_name}` is missing from the working tree ({} is back at HEAD content, as after `git stash`, `git restore` or `git checkout -- <path>`); bring it back with `git stash pop` when a stash holds it or with `arks lane repair {lane_name} --restore-content`, or pass `--allow-revert` to `arks lane commit` to commit the removal on purpose",
        paths.join(", ")
    )
}

/// Refusal for a lane commit that would record the removal of reverted content.
pub(crate) fn reverted_refusal(lane_name: &str, paths: &[String]) -> KineticError {
    KineticError::InvalidOp(format!(
        "cannot commit lane `{lane_name}`: {}",
        reverted_message(lane_name, paths)
    ))
}

/// Write the composite committed content back to every reverted path of `target_lane`
/// (or of every lane applied in this worktree). Returns the restored paths.
///
/// Touches only reverted paths, which hold exactly their `HEAD` content, so no
/// uncommitted edit is overwritten. The index, lane manifests, and refs do not change.
pub fn restore_reverted_lane_content(
    repo: &mut Repository,
    work_tree: &Path,
    target_lane: Option<&str>,
    checkin_convert: Option<&CheckinConvertFn<'_>>,
) -> Result<Vec<String>, KineticError> {
    if let Some(name) = target_lane {
        validate_lane_name(name)?;
    }
    let cur_wt = worktree_id_for_repo(repo);
    let _lock = acquire_worktree_lock(repo.common_dir(), &cur_wt, "lane repair")?;
    let lanes = load_lanes_map(repo.common_dir())?;
    if let Some(name) = target_lane
        && !lanes.contains_key(name)
    {
        return Err(KineticError::NotFound(format!("lane `{name}`")));
    }
    let Some(head) = head_flat(repo)? else {
        return Ok(Vec::new());
    };
    let applied: Vec<&LaneRecord> = lanes
        .values()
        .filter(|l| l.is_applied_in(&cur_wt))
        .collect();
    let comp_tree = composite_committed_tree(repo, &applied)?;
    let comp_flat = flatten_tree_with_mode(repo, oid_kind_for(repo), comp_tree)?;
    let wt = scan_working_tree_with_converter(repo, work_tree, &comp_flat, checkin_convert)?;

    let mut paths: BTreeSet<String> = BTreeSet::new();
    for lane in &applied {
        if target_lane.is_none_or(|t| t == lane.name) {
            paths.extend(reverted_lane_paths(repo, lane, &head, &wt)?);
        }
    }
    // A path the composite projection leaves at its `HEAD` entry has nothing to restore.
    paths.retain(|p| comp_flat.get(p) != head.get(p));
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    // Describe the working tree as "composite, except the reverted paths at HEAD", so
    // materialization rewrites exactly those paths.
    let mut prev_flat = comp_flat.clone();
    for path in &paths {
        match head.get(path) {
            Some(entry) => {
                prev_flat.insert(path.clone(), *entry);
            }
            None => {
                prev_flat.remove(path);
            }
        }
    }
    let format = repo.object_format();
    let prev_tree = write_flat_tree(repo, format, &prev_flat)?;
    materialize_tree_to_work_tree_against(repo, work_tree, comp_tree, Some(prev_tree), &paths)?;
    Ok(paths.into_iter().collect())
}
