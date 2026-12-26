//! `am` beside the lock that another command has on the index.
//!
//! Measured with git 2.43.0 and 2.56.1.

use super::NOT_BEGUN;
use crate::cmd::dry_run_index::refuse_locked;
use crate::error::CliResult;
use crate::index_lock::as_error;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// What [`NOT_BEGUN`] has in it after such a stop.
const LOCKED: &str = "locked";

/// Before the first mail is read. The mails stay, for `--skip`, `--abort` and `--quit`.
pub(super) fn refuse_to_begin(repo: &Repository, dir: &Path) -> CliResult<()> {
    let Err(why) = refuse_locked(repo) else {
        return Ok(());
    };
    fs::write(dir.join(NOT_BEGUN), LOCKED)?;
    let then = "fatal: unable to write index file";
    Err(as_error(&why, 128, then))
}

/// Whether `--abort` goes back to where `am` began. After a stop for staged changes, which are
/// older than `am`, it does not: they stay.
pub(super) fn goes_back(dir: &Path) -> bool {
    fs::read(dir.join(NOT_BEGUN)).map_or(true, |why| why == LOCKED.as_bytes())
}
