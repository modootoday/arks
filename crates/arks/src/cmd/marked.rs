//! Files that Git does not look at: entries with the skip-worktree or the assume-unchanged bit.
//!
//! Primary: <https://git-scm.com/docs/git-update-index> ("Using assume-unchanged bit",
//! "Skip-worktree bit") and <https://git-scm.com/docs/git-config> (`core.sparseCheckout`,
//! `sparse.expectFilesOutsideOfPatterns`). What `reset --hard` refuses is measured with git
//! 2.43.0 and 2.56.1.

use crate::cmd::attr::EolConfig;
use crate::cmd::shared::{file_times, index_file_mtime};
use crate::cmd::switch_tree::TreeFile;
use crate::error::{CliError, CliResult};
use crate::util::{read_index, write_index};
use arks_index::{CE_VALID, IndexEntry};
use arks_repo::Repository;
use std::collections::HashMap;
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

/// The marked entries under `reset --hard`. Git leaves the file of such an entry to the user
/// (#1013, #1553).
pub(crate) struct Marks {
    /// Skip-worktree entries that the target has as well: neither the entry nor the file is
    /// touched, whatever stands in its place.
    pub leave: HashMap<String, IndexEntry>,
    /// Entries that get their bit back: whether that is skip-worktree or assume-unchanged.
    bits: HashMap<String, bool>,
}

impl Marks {
    /// Refused when an entry changes and its file was changed too.
    pub(crate) fn before_reset(
        repo: &Repository,
        work: &Path,
        prior: &[IndexEntry],
        target: &HashMap<String, TreeFile>,
        rev: &str,
    ) -> CliResult<Self> {
        let mut marks = Self {
            leave: HashMap::new(),
            bits: HashMap::new(),
        };
        // A sparse checkout puts the bits of the changed entries back itself.
        let sparse = crate::cmd::sparse_checkout::is_sparse(repo);
        for e in prior.iter().filter(|e| e.stage() == 0 && is_marked(e)) {
            let to = target.get(&e.path);
            let same = to.is_some_and(|f| f.oid == e.oid && f.mode == e.mode);
            if !same && is_touched(repo, work, e) {
                return Err(CliError::Exit(
                    128,
                    format!(
                        "error: Entry '{}' not uptodate. Cannot merge.
fatal: Could not reset index file to revision '{rev}'.",
                        e.path
                    ),
                ));
            }
            match (same, e.is_skip_worktree()) {
                (true, true) => drop(marks.leave.insert(e.path.clone(), e.clone())),
                (true, false) => drop(marks.bits.insert(e.path.clone(), false)),
                (false, true) if !sparse => drop(marks.bits.insert(e.path.clone(), true)),
                _ => {}
            }
        }
        Ok(marks)
    }

    /// Give the entries of the new index the bits back.
    pub(crate) fn put_back(&self, repo: &Repository) -> CliResult<()> {
        if self.bits.is_empty() {
            return Ok(());
        }
        let mut index = read_index(repo)?;
        for e in &mut index.entries {
            match self.bits.get(&e.path) {
                Some(true) => crate::cmd::sparse_checkout::set_skip_worktree(e, true),
                Some(false) => e.flags |= CE_VALID,
                None => {}
            }
        }
        if index.entries.iter().any(|e| e.flags_extended.is_some()) {
            index.version = index.version.max(3);
        }
        write_index(repo, &index)
    }
}
