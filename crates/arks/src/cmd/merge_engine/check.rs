//! Whether files of the user are in the way of a merge.

use super::edited::refuse_edited;
use super::untracked::{files_written, leave_outside, refuse_untracked};
use super::{MergeLabels, plan_trees};
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::path::Path;

/// Refused as by `merge_trees_worktree` with `ours_tree` checked out, when files of the user are in
/// the way. Changes nothing. Else the names of the files that the merge writes.
pub(crate) fn may_merge_in_worktree(
    repo: &mut Repository,
    work: &Path,
    [base_tree, ours_tree, theirs_tree]: [&Oid; 3],
    labels: &MergeLabels,
) -> CliResult<BTreeSet<String>> {
    let mut plan = plan_trees(repo, base_tree, ours_tree, theirs_tree, labels)?;
    leave_outside(repo, work, &mut plan.ops, true)?;
    refuse_edited(repo, work, &plan.ops, true)?;
    refuse_untracked(repo, work, &plan.ops, true)?;
    Ok(files_written(&plan.ops, true).map(str::to_owned).collect())
}
