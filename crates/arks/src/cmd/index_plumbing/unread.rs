//! Files that need not be read, because the index knows their size and times.

use crate::cmd::shared::CtimeCheck;
use crate::error::CliResult;
use arks_index::{Index, IndexEntry};
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// Whether the file still has the size, the times, the owner and the mode of its entry.
pub(super) fn same_stat(
    repo: &Repository,
    e: &IndexEntry,
    meta: &fs::Metadata,
    ctime: CtimeCheck,
) -> bool {
    let (cs, cn, ms, mn) = crate::cmd::shared::file_times(meta);
    #[cfg(unix)]
    let (ino, uid, gid) = {
        use std::os::unix::fs::MetadataExt;
        (meta.ino() as u32, meta.uid(), meta.gid())
    };
    #[cfg(not(unix))]
    let (ino, uid, gid) = (e.ino, e.uid, e.gid);
    let mode = if meta.file_type().is_symlink() {
        0o120000
    } else if meta.is_dir() {
        0o040000
    } else {
        crate::cmd::shared::file_mode(meta)
    };
    e.mtime_sec == ms
        && e.mtime_nsec == mn
        && ctime.matches((e.ctime_sec, e.ctime_nsec), (cs, cn))
        && e.ino == ino
        && e.uid == uid
        && e.gid == gid
        && e.size == meta.len().min(u32::MAX as u64) as u32
        && (e.mode == mode
            || !super::filemode_trusted(repo) && e.mode & 0o170000 == mode & 0o170000)
}

/// What `update-index` looks at to leave a file unread.
#[derive(Clone, Copy)]
pub(super) struct Known {
    index_time: Option<(u32, u32)>,
    ctime: CtimeCheck,
}

impl Known {
    pub(super) fn load(repo: &Repository) -> CliResult<Self> {
        Ok(Self {
            index_time: index_file_mtime(repo),
            ctime: CtimeCheck::load(repo)?,
        })
    }

    /// An entry as young as the index, in whole seconds, proves nothing: it has to be written
    /// again. Cite: <https://git-scm.com/docs/racy-git>.
    pub(super) fn is_young(&self, e: &IndexEntry) -> bool {
        self.index_time.is_none_or(|(sec, _)| e.mtime_sec >= sec)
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
        same_stat(repo, e, meta, self.ctime)
    }
}

pub(super) fn index_file_mtime(repo: &Repository) -> Option<(u32, u32)> {
    let meta = fs::metadata(repo.index_path()).ok()?;
    let (_, _, s, n) = crate::cmd::shared::file_times(&meta);
    Some((s, n))
}

/// Whether the file of `e` does not count, because the user has marked the entry.
pub(super) fn is_marked(e: &IndexEntry, file: &Path) -> bool {
    let is_file = || fs::symlink_metadata(file).is_ok_and(|m| !m.is_dir());
    e.is_skip_worktree() || e.is_assume_unchanged() && is_file()
}

pub(super) fn has_extension(index: &Index, signature: &[u8; 4]) -> bool {
    index.extensions.iter().any(|e| e.signature == *signature)
}
