//! Whether files of the user are in the way of a merge.

use super::edited::refuse_edited;
use super::untracked::refuse_untracked;
use super::{MergeLabels, plan_trees};
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::path::Path;

/// Refused as by `merge_trees_worktree` with `ours_tree` checked out, when files of the user are in
/// the way. Changes nothing.
pub(crate) fn may_merge_in_worktree(
    repo: &mut Repository,
    work: &Path,
    [base_tree, ours_tree, theirs_tree]: [&Oid; 3],
    labels: &MergeLabels,
) -> CliResult<()> {
    let plan = plan_trees(repo, base_tree, ours_tree, theirs_tree, labels)?;
    refuse_edited(repo, work, &plan.ops, true)?;
    refuse_untracked(repo, work, &plan.ops, true)
}
