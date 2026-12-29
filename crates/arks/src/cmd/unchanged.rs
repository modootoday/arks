//! The files that the index knows as unchanged.
//!
//! Primary: <https://git-scm.com/docs/git-config> (`core.trustCtime`),
//! <https://git-scm.com/docs/racy-git>.

use super::attr::EolConfig;
use super::file_record::FileRecords;
use super::marked::is_marked;
use super::merge_engine::records::has_content;
use super::shared::file_mode;
use crate::error::CliResult;
use arks_index::IndexEntry;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// The entries whose files the index knows as unchanged, by their paths. `reset --hard`,
/// `checkout -- <file>` and `restore` leave these files alone. The file of an entry that is not
/// older than the index file can have an edit that does not show, so its content is compared.
pub(crate) struct Unchanged(HashMap<String, IndexEntry>);

impl Unchanged {
    /// Of `entries`, which are those that the command would write. The caller holds the lock since
    /// it has read them.
    pub(crate) fn of<'a>(
        repo: &Repository,
        work: &Path,
        entries: impl IntoIterator<Item = &'a IndexEntry>,
    ) -> CliResult<Self> {
        let records = FileRecords::load(repo)?;
        let eol = EolConfig::load(repo.git_dir());
        let mode_counts = super::merge_engine::mode_counts(repo);
        let is_unchanged = |e: &&IndexEntry| {
            let has_mark = is_marked(e) || e.flags_extended.is_some_and(|marks| marks != 0);
            let Ok(file) = fs::symlink_metadata(work.join(&e.path)) else {
                return false;
            };
            let same_kind = match e.mode & 0o170000 {
                0o100000 => file.is_file() && (!mode_counts || file_mode(&file) == e.mode),
                0o120000 => file.is_symlink(),
                _ => false,
            };
            e.stage() == 0
                && !has_mark
                && same_kind
                && records.fit(e, &file)
                && (records.is_older(e) || has_content(repo, work, e, &file, &eol))
        };
        let unchanged = entries.into_iter().filter(is_unchanged);
        let by_path = unchanged.map(|e| (e.path.clone(), e.clone()));
        Ok(Self(by_path.collect()))
    }

    /// The entry of `path`, when it has this blob and mode.
    pub(crate) fn with(&self, path: &str, oid: Oid, mode: u32) -> Option<&IndexEntry> {
        let entry = self.0.get(path);
        entry.filter(|entry| (entry.oid, entry.mode) == (oid, mode))
    }

    /// Whether the file of `path` has the content `wanted` already.
    pub(crate) fn is(&self, path: &str, wanted: Option<&(Oid, u32)>) -> bool {
        wanted.is_some_and(|(oid, mode)| self.with(path, *oid, *mode).is_some())
    }
}
