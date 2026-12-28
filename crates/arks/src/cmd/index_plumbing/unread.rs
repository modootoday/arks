//! Files that need not be read, because the index knows their size and times.

use crate::cmd::file_record::FileRecords;
use crate::cmd::shared::TrustedModes;
use crate::error::CliResult;
use arks_index::{Index, IndexEntry};
use arks_repo::Repository;
use std::fs;
use std::path::Path;

fn same_mode(repo: &Repository, e: &IndexEntry, meta: &fs::Metadata) -> bool {
    let mode = if meta.file_type().is_symlink() {
        0o120000
    } else if meta.is_dir() {
        0o040000
    } else {
        crate::cmd::shared::file_mode(meta)
    };
    // Where the disk has no execute bit or no links, the entry says what the file is.
    let as_entry = || {
        crate::cmd::shared::effective_file_mode(meta, Some(e.mode), TrustedModes::of(repo), None)
    };
    e.mode == mode || meta.is_file() && e.mode == as_entry()
}

/// What `update-index` looks at to leave a file unread: whole seconds, as git.
#[derive(Clone, Copy)]
pub(super) struct Known {
    pub(super) records: FileRecords,
}

impl Known {
    pub(super) fn load(repo: &Repository) -> CliResult<Self> {
        let records = FileRecords::load(repo)?;
        Ok(Self { records })
    }

    /// An entry as young as the index proves nothing: it has to be written again.
    /// Cite: <https://git-scm.com/docs/racy-git>.
    pub(super) fn is_young(&self, e: &IndexEntry) -> bool {
        !self.records.is_older(e)
    }

    /// Whether the file need not be read.
    pub(super) fn is_unchanged(
        &self,
        repo: &Repository,
        e: &IndexEntry,
        meta: &fs::Metadata,
    ) -> bool {
        !self.is_young(e) && self.has_stat_of(repo, e, meta)
    }

    /// The same for a file whose content has been compared.
    pub(super) fn has_stat_of(
        &self,
        repo: &Repository,
        e: &IndexEntry,
        meta: &fs::Metadata,
    ) -> bool {
        self.records.fit(e, meta) && same_mode(repo, e, meta)
    }
}

/// Whether the file of `e` does not count, because the user has marked the entry.
pub(super) fn is_marked(e: &IndexEntry, file: &Path) -> bool {
    let is_file = || fs::symlink_metadata(file).is_ok_and(|m| !m.is_dir());
    e.is_skip_worktree() || e.is_assume_unchanged() && is_file()
}

pub(super) fn has_extension(index: &Index, signature: &[u8; 4]) -> bool {
    index.extensions.iter().any(|e| e.signature == *signature)
}
