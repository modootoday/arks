//! Where a switch goes, and how it takes a file whose line ends alone were changed.

use super::attr::EolConfig;
use super::file_record::FileRecords;
use super::merge_engine::records::has_content;
use super::switch_tree::worktree_clean;
use crate::error::CliResult;
use arks_index::IndexEntry;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// The commit to switch to. A plain [`Oid`] is one without `--merge`.
#[derive(Clone, Copy)]
pub(crate) struct Goal<'a> {
    pub(super) commit: &'a Oid,
    /// `-m` or `--conflict=<style>`: a file that has the content of its entry has nothing to
    /// merge. It is written, also when its line ends show an edit. Measured with git 2.43.0 and
    /// 2.56.1. Cite: <https://git-scm.com/docs/git-checkout> (`--merge`).
    pub(super) merges: bool,
}

impl<'a> From<&'a Oid> for Goal<'a> {
    fn from(commit: &'a Oid) -> Self {
        Self {
            commit,
            merges: false,
        }
    }
}

impl Goal<'_> {
    /// Whether the file of `entry` has an edit that stops the switch.
    pub(super) fn is_stopped_by(
        self,
        repo: &Repository,
        work: &Path,
        eol: &EolConfig,
        records: FileRecords,
        entry: Option<&IndexEntry>,
    ) -> CliResult<bool> {
        let Some(entry) = entry else {
            return Ok(false);
        };
        if worktree_clean(repo, work, eol, records, &entry.path, Some(entry))? {
            return Ok(false);
        }
        Ok(!self.merges || !has_only_other_line_ends(repo, work, eol, records, entry))
    }
}

fn has_only_other_line_ends(
    repo: &Repository,
    work: &Path,
    eol: &EolConfig,
    records: FileRecords,
    entry: &IndexEntry,
) -> bool {
    let Ok(file) = fs::symlink_metadata(work.join(&entry.path)) else {
        return false;
    };
    // Without a size the content decides.
    let mut by_content = entry.clone();
    by_content.size = 0;
    FileRecords::has_other_size(entry, &file)
        && records.same_mode(entry, &file)
        && has_content(repo, work, &by_content, &file, eol)
}
