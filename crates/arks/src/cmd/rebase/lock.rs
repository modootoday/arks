//! The lock of the index for a rebase: `--continue`, `--skip` and `--abort`.

use crate::cmd::dry_run_index::refuse_locked;
use crate::error::{CliError, CliResult};
use crate::index_lock::{as_error, keep};
use arks_index::IndexLockGuard;
use arks_repo::Repository;

/// The lock for the way back of `--skip` and `--abort`, before the first file changes; `last` is
/// the last line that git says.
pub(super) fn hold_to_go_back(repo: &Repository, last: &str) -> CliResult<IndexLockGuard> {
    keep(repo).map_err(|e| as_error(&e, 128, &format!("fatal: {last}")))
}

/// `--continue` commits what is staged. Beside a lock of another command there is no commit, and
/// the rebase stays where it was.
pub(super) fn refuse_to_commit(repo: &Repository) -> CliResult<()> {
    refuse_locked(repo).map_err(|e| match e {
        CliError::Exit(128, why) => {
            CliError::Exit(1, format!("{why}\nerror: could not commit staged changes."))
        }
        e => e,
    })
}

/// A step that found the lock of another command: git ends with 1, as for every step that goes
/// back on the todo list.
pub(super) fn refused_step(e: CliError) -> CliError {
    match &e {
        CliError::Exit(128, why) if why.starts_with("fatal: Unable to create '") => {
            CliError::Exit(1, why.replacen("fatal:", "error:", 1))
        }
        _ => e,
    }
}
