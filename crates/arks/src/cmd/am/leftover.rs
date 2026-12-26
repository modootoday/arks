//! What `am` finds in `.git/rebase-apply` before it starts.
//!
//! git takes a directory with both `next` and `last` for a session. Anything else in that place
//! is a leftover, and only `--abort` and `--quit` take it away. Measured with git 2.43.0 and
//! 2.56.1.
//!
//! Cite: <https://git-scm.com/docs/git-am>.

use crate::error::{CliError, CliResult};
use std::fs;
use std::path::Path;

pub(super) fn not_resuming() -> CliError {
    CliError::fatal("Resolve operation not in progress, we are not resuming.")
}

/// An open session takes no other mails.
pub(super) fn check_mails(dir: &Path) -> CliResult<()> {
    if is_session(dir) || is_rebase(dir) {
        return Err(CliError::fatal(
            "previous rebase directory .git/rebase-apply still exists but mbox given.",
        ));
    }
    check_leftover(dir)
}

/// May `action` go on with a session? `false` when it is done already.
pub(super) fn check_action(dir: &Path, action: &str) -> CliResult<bool> {
    if is_session(dir) {
        return Ok(true);
    }
    // The state of a `rebase --apply` is for `rebase` only.
    if is_rebase(dir) || dir.symlink_metadata().is_err() {
        return Err(not_resuming());
    }
    if !matches!(action, "abort" | "quit") {
        check_leftover(dir)?;
    }
    if dir.symlink_metadata().is_ok_and(|found| found.is_dir()) {
        fs::remove_dir_all(dir)?;
    }
    Ok(false)
}

/// The numbers alone do not tell: `rebase --apply` has them too.
fn is_session(dir: &Path) -> bool {
    dir.join("next").exists() && dir.join("last").exists() && !is_rebase(dir)
}

fn is_rebase(dir: &Path) -> bool {
    dir.join("onto").exists()
}

fn check_leftover(dir: &Path) -> CliResult<()> {
    if dir.symlink_metadata().is_err() {
        return Ok(());
    }
    Err(CliError::fatal(
        "Stray .git/rebase-apply directory found.\nUse \"git am --abort\" to remove it.",
    ))
}
