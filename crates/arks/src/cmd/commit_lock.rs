//! `index.lock` of a commit that stages something itself: with `-a`, `-p` or paths.
//!
//! What it stages goes into the lock file, which its hooks and its editor are told of. The lock
//! becomes the index when the branch has moved. Without a commit it goes, and the index is as it
//! was before.
//!
//! Cite: <https://git-scm.com/docs/git-commit>, <https://git-scm.com/docs/githooks>.

use crate::error::{CliError, CliResult};
use crate::util::{read_index, write_index};
use arks_index::{IndexLockGuard, index_lock_path};
use arks_repo::{IndexStandIn, Repository};
use std::fs;

/// While this lives, commands of this process read and write the lock file as the index.
pub(super) struct StagedInLock {
    stand_in: IndexStandIn,
    lock: IndexLockGuard,
}

impl StagedInLock {
    pub(super) fn new(repo: &Repository) -> CliResult<Self> {
        let index = repo.index_path();
        let lock = crate::index_lock::keep(repo).or_else(|why| {
            // An index that cannot be read counts first.
            read_index(repo)?;
            Err(why)
        })?;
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
