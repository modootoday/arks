//! The lock of the index for a cherry-pick or revert.

use super::{Op, Opts};
use crate::error::{CliError, CliResult};
use crate::index_lock::{as_error, keep};
use arks_index::IndexLockGuard;
use arks_repo::Repository;

/// The lock, with the words that git ends with beside a lock of another command.
pub(super) fn hold_to_pick(repo: &Repository, op: Op, o: &Opts) -> CliResult<IndexLockGuard> {
    keep(repo).map_err(|e: CliError| match o.no_commit {
        true => e,
        false => as_error(&e, 128, &format!("fatal: {} failed", op.name())),
    })
}
