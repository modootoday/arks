//! `index.lock`, held while a command reads the index, does its work and writes the index.
//!
//! Two commands can then not start from the same index, and drop each other's changes.
//! Cite: <https://git-scm.com/docs/api-lockfile>.

use crate::error::{CliError, CliResult};
use arks_index::IndexLockGuard;
use arks_repo::Repository;
use std::path::Path;
use std::sync::{Mutex, Once, PoisonError};

/// Take the lock before the index is read. The next write of the index ends it. When another
/// process has it, the command ends with 128 and has changed nothing.
pub(crate) fn hold(repo: &Repository) -> CliResult<IndexLockGuard> {
    Ok(arks_index::hold_index_lock(&repo.index_path())?)
}

/// [`hold`] for a command that writes the index more than once: the lock stays until the guard
/// goes. That has to be before a hook or an editor runs.
pub(crate) fn keep(repo: &Repository) -> CliResult<IndexLockGuard> {
    Ok(arks_index::keep_index_lock(&repo.index_path())?)
}

/// [`hold`] for a command that goes on with what it has read before: 128 when another process has
/// changed the index since.
pub(crate) fn hold_as_read(repo: &Repository) -> CliResult<IndexLockGuard> {
    Ok(arks_index::hold_index_lock_as_read(&repo.index_path())?)
}

/// [`keep`] for a command that has read the index before with [`crate::util::read_index_first`],
/// as `reset` does, and goes on with that reading.
pub(crate) fn keep_after_reading(repo: &Repository) -> CliResult<IndexLockGuard> {
    Ok(arks_index::keep_index_lock_after_reading(
        &repo.index_path(),
    )?)
}

/// An index that cannot be read counts before a lock of another command.
pub(crate) fn first_readable(
    repo: &Repository,
    lock: CliResult<IndexLockGuard>,
) -> CliResult<IndexLockGuard> {
    if lock.is_err() {
        crate::util::read_index(repo)?;
    }
    lock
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

/// What the last command that got no lock says.
static REFUSAL: Mutex<Option<String>> = Mutex::new(None);

/// The error of a command that gets no lock.
pub(crate) fn refusal(why: String) -> CliError {
    let why = format!("fatal: {why}");
    *REFUSAL.lock().unwrap_or_else(PoisonError::into_inner) = Some(why.clone());
    CliError::Exit(128, why)
}

/// Whether `why` is a [`refusal`]. The words alone do not tell: a name can stand in any error.
pub(crate) fn is_refusal(why: &CliError) -> bool {
    let last = REFUSAL.lock().unwrap_or_else(PoisonError::into_inner);
    matches!(why, CliError::Exit(128, why) if last.as_ref() == Some(why))
}

/// What git says about a lock file that is there.
pub(crate) fn is_there(lock: impl std::fmt::Display) -> String {
    let lock = crate::cmd::pathspec_args::shown(Path::new(&lock.to_string()));
    format!(
        "Unable to create '{lock}': File exists.\n\nAnother git process seems to be running in \
         this repository, or the lock file may be stale"
    )
}

/// `why` as the commands say it that end with a status of their own: `error:` for `fatal:`, and
/// what they say after it.
pub(crate) fn as_error(why: &CliError, status: u8, then: &str) -> CliError {
    let text = why.to_string();
    let text = text.strip_prefix("fatal: ").unwrap_or(&text);
    CliError::Exit(status, format!("error: {text}\n{then}"))
}
