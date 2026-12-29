//! The commit of a workspace whose files are in a directory.

use super::colocated;
use crate::error::CliResult;
use crate::util::work_tree;
use arks_index::CE_SKIP_WORKTREE;
use arks_kinetic::{SparseProfile, WorkspaceRecord};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::path::Path;

/// The paths that the index marks as not in the directory: outside of a sparse profile or
/// checkout. A commit of the directory does not delete them.
pub(super) fn outside(repo: &Repository, id: &str) -> CliResult<BTreeSet<String>> {
    let index = colocated::linked_worktree_admin_dir(repo, id).join("index");
    if !index.exists() {
        return Ok(BTreeSet::new());
    }
    let (_lock, index) = arks_kinetic::lock_and_read_index(&index, repo.oid_kind())?;
    let is_marked = |flags: Option<u16>| flags.is_some_and(|f| f & CE_SKIP_WORKTREE != 0);
    let entries = index.into_iter().flat_map(|index| index.entries);
    let marked = entries.filter(|entry| is_marked(entry.flags_extended));
    Ok(marked.map(|entry| entry.path).collect())
}

/// Move the branch or the `HEAD` of the workspace from the commit `from` to `to`, and its index
/// with it. The caller holds the index.
pub(super) fn advance(
    repo: &mut Repository,
    rec: &WorkspaceRecord,
    root: &Path,
    [from, to]: [&Oid; 2],
) -> CliResult<()> {
    let id = &rec.workspace_id;
    let admin = colocated::linked_worktree_admin_dir(repo, id);
    if !admin.is_dir() {
        return Ok(());
    }
    let profile = rec.profile.as_deref().and_then(|name| {
        SparseProfile::load_resolved_from_tree(repo, to, name)
            .or_else(|_| SparseProfile::load_resolved_from_dir(root, name))
            .or_else(|_| {
                work_tree(repo)
                    .map_err(|e| arks_kinetic::KineticError::InvalidFormat(e.to_string()))
                    .and_then(|wt| SparseProfile::load_resolved_from_dir(&wt, name))
            })
            .ok()
    });
    let branch = colocated::linked_worktree_info_for_workspace(repo, id).and_then(|i| i.branch);
    if let Some(branch) = branch {
        repo.refs_mut().update(&branch, to, Some(from))?;
    } else if let Some(mut linked) = super::ws::ws_commit_hook_repo(repo, id) {
        linked.refs_mut().update("HEAD", to, Some(from))?;
    } else {
        let line = format!("{}\n", to.to_hex());
        arks_refs::write_ref_locked(&admin.join("HEAD"), line.as_bytes())?;
    }
    let index = admin.join("index");
    colocated::sync_index_to_tree_at(repo, Some(root), &index, to, profile.as_ref())
}
