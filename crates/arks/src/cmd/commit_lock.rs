//! `index.lock` of a commit.
//!
//! A plain commit has it from before it reads the index until it has written it, which is before
//! the first hook runs. What a commit stages itself, with `-a`, `-p` or paths, goes into the lock
//! file, which its hooks and its editor are told of. The lock becomes the index when the branch
//! has moved. Without a commit it goes, and the index is as it was before.
//!
//! Cite: <https://git-scm.com/docs/git-commit>, <https://git-scm.com/docs/githooks>.

use crate::error::{CliError, CliResult};
use crate::index_lock::{first_readable, hold, keep};
use crate::util::{read_index, write_index};
use arks_index::{IndexLockGuard, index_lock_path};
use arks_repo::{IndexStandIn, Repository};
use std::fs;

pub(super) enum CommitLock {
    Staged(StagedInLock),
    Plain(IndexLockGuard),
}

impl CommitLock {
    pub(super) fn new(repo: &Repository, stages: bool) -> CliResult<Self> {
        if stages {
            return StagedInLock::new(repo).map(Self::Staged);
        }
        let lock = first_readable(repo, hold(repo))?;
        Ok(Self::Plain(lock))
    }

    /// The index is written and no hook has run: from here on others may write it, unless the
    /// commit has staged something itself.
    pub(super) fn after_writing(self) -> Option<StagedInLock> {
        match self {
            Self::Staged(lock) => Some(lock),
            Self::Plain(lock) => {
                drop(lock);
                None
            }
        }
    }
}

/// While this lives, commands of this process read and write the lock file as the index.
pub(super) struct StagedInLock {
    stand_in: IndexStandIn,
    lock: IndexLockGuard,
}

impl StagedInLock {
    fn new(repo: &Repository) -> CliResult<Self> {
        let index = repo.index_path();
        let lock = first_readable(repo, keep(repo))?;
        let file = index_lock_path(&index);
        let is_there = index.exists();
        if is_there {
            lock.fill(&fs::read(&index)?)?;
            // With the time of the index: young entries are known by it.
            let time = fs::metadata(&index)?.modified()?;
            let file = fs::File::options().write(true).open(&file)?;
            file.set_modified(time)?;
        }
        let empty = (!is_there).then(|| read_index(repo)).transpose()?;
        let stand_in = IndexStandIn::new(index, file);
        if let Some(empty) = empty {
            write_index(repo, &empty)?;
        }
        Ok(Self { stand_in, lock })
    }

    /// The branch has moved: what is staged now, by a hook as well, becomes the index.
    pub(super) fn keep(self) -> CliResult<()> {
        drop(self.stand_in);
        // It fails when a hook has taken the file away.
        self.lock.finish().map_err(|_| {
            CliError::fatal(
                "repository has been updated, but unable to write\n\
                 new index file. Check that disk is not full and quota is\n\
                 not exceeded, and then \"git restore --staged :/\" to recover.",
            )
        })
    }
}
