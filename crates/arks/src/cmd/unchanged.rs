//! The files that the index knows as unchanged.
//!
//! Primary: <https://git-scm.com/docs/git-config> (`core.trustCtime`),
//! <https://git-scm.com/docs/racy-git>.

use super::file_record::FileRecords;
use super::marked::is_marked;
use super::shared::file_mode;
use crate::error::CliResult;
use arks_index::IndexEntry;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// The entries whose files the index knows as unchanged, by their paths. `reset --hard`,
/// `checkout -- <file>` and `restore` leave these files alone.
pub(crate) struct Unchanged(HashMap<String, IndexEntry>);

impl Unchanged {
    pub(crate) fn of(repo: &Repository, work: &Path, entries: &[IndexEntry]) -> CliResult<Self> {
        let records = FileRecords::load(repo)?;
        let mode_counts = super::merge_engine::mode_counts(repo);
        let is_unchanged = |e: &&IndexEntry| {
            let is_plain = e.stage() == 0 && !is_marked(e) && e.mode & 0o170000 == 0o100000;
            is_plain
                && fs::symlink_metadata(work.join(&e.path)).is_ok_and(|file| {
                    let same_mode = !mode_counts || file_mode(&file) == e.mode;
                    file.is_file() && same_mode && records.hold(e, &file)
                })
        };
        let unchanged = entries.iter().filter(is_unchanged);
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
