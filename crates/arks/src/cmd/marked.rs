//! Files that Git does not look at: entries with the skip-worktree or the assume-unchanged bit.
//!
//! Primary: <https://git-scm.com/docs/git-update-index> ("Using assume-unchanged bit",
//! "Skip-worktree bit") and <https://git-scm.com/docs/git-config> (`core.sparseCheckout`,
//! `sparse.expectFilesOutsideOfPatterns`). What `reset --hard` refuses is measured with git
//! 2.43.0 and 2.56.1.

use crate::cmd::attr::EolConfig;
use crate::cmd::shared::{file_times, index_file_mtime};
use arks_index::IndexEntry;
use arks_repo::Repository;
use std::path::Path;

/// Whether the file of `e` is not looked at.
pub(crate) fn is_marked(e: &IndexEntry) -> bool {
    e.is_skip_worktree() || e.is_assume_unchanged()
}

/// In a sparse checkout a file that is there, although its entry has the skip-worktree bit, is
/// a file like any other: the bit is taken away, unless `sparse.expectFilesOutsideOfPatterns`
/// is set.
pub(crate) fn look_at_present_files(repo: &Repository, work: &Path, entries: &mut [IndexEntry]) {
    let config = arks_config::ConfigSet::load(Some(repo.common_dir()));
    if !crate::cmd::sparse_checkout::is_sparse(repo)
        || config.get_bool("sparse.expectFilesOutsideOfPatterns") == Some(true)
    {
        return;
    }
    for e in entries.iter_mut().filter(|e| e.is_skip_worktree()) {
        let there = work.join(&e.path).symlink_metadata();
        if there.is_ok_and(|m| !m.is_dir()) {
            crate::cmd::sparse_checkout::set_skip_worktree(e, false);
        }
    }
}

/// Whether `reset` finds the file of a marked entry changed. Size and time decide, so a file
/// that was only touched counts as changed; one that is gone does not. The content is read when
/// the time cannot tell ([racy-git](https://git-scm.com/docs/racy-git)).
pub(crate) fn is_touched(repo: &Repository, work: &Path, e: &IndexEntry) -> bool {
    let file = work.join(&e.path);
    let Ok(meta) = file.symlink_metadata() else {
        return false;
    };
    let (_, _, sec, nsec) = file_times(&meta);
    let size = meta.len().min(u64::from(u32::MAX)) as u32;
    if meta.is_dir() || (e.size, e.mtime_sec, e.mtime_nsec) != (size, sec, nsec) {
        return true;
    }
    if index_file_mtime(repo).is_some_and(|index| (sec, nsec) < index) {
        return false;
    }
    let Ok(bytes) = std::fs::read(&file) else {
        return true;
    };
    let eol = EolConfig::load(repo.common_dir());
    let found = eol.worktree_blob_oid(repo, work, &e.path, Some(&e.oid), &bytes);
    !meta.is_symlink() && found.ok() != Some(e.oid)
}
