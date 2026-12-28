//! The lock of the index for a stash.

use crate::error::CliResult;
use crate::index_lock::{as_error, first_readable, keep};
use arks_index::IndexLockGuard;
use arks_repo::Repository;

/// The lock, with the words that git ends with beside a lock of another command.
pub(super) fn hold(repo: &Repository, status: u8) -> CliResult<IndexLockGuard> {
    let lock = keep(repo).map_err(|e| as_error(&e, status, "error: could not write index"));
    first_readable(repo, lock)
}
