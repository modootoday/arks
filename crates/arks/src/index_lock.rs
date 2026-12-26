//! `index.lock`, held while a command reads the index, does its work and writes the index.
//!
//! Two commands can then not start from the same index, and drop each other's changes.
//! Cite: <https://git-scm.com/docs/api-lockfile>.

use crate::error::CliResult;
use arks_index::IndexLockGuard;
use arks_repo::Repository;
use std::sync::Once;

/// Take the lock before the index is read. The next write of the index ends it. When another
/// process has it, the command ends with 128 and has changed nothing.
pub(crate) fn hold(repo: &Repository) -> CliResult<IndexLockGuard> {
    end_with_the_process();
    Ok(arks_index::hold_index_lock(&repo.index_path())?)
}

/// [`hold`] for a command that writes the index more than once: the lock stays until the guard
/// goes. That has to be before a hook or an editor runs.
pub(crate) fn keep(repo: &Repository) -> CliResult<IndexLockGuard> {
    end_with_the_process();
    Ok(arks_index::keep_index_lock(&repo.index_path())?)
}

/// A process that is ended by a signal, or by a panic that aborts it, leaves no lock.
pub(crate) fn end_with_the_process() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        crate::ending::clear_on_signal();
        if cfg!(panic = "abort") {
            let before = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                arks_index::remove_index_locks();
                before(info);
            }));
        }
    });
}

/// What git says about a lock file that is there.
pub(crate) fn is_there(lock: impl std::fmt::Display) -> String {
    format!(
        "Unable to create '{lock}': File exists.\n\nAnother git process seems to be running in \
         this repository, or the lock file may be stale"
    )
}
