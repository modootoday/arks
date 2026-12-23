//! `commit` at a merge, a `cherry-pick` or a step of `rebase` that has stopped.
//!
//! Cite: <https://git-scm.com/docs/git-commit> (`--amend`, `--reset-author`);
//! <https://git-scm.com/docs/git-cherry-pick>.

use crate::cmd::log_format::read_commit;
use crate::error::{CliError, CliResult};
use arks_object::Commit;
use arks_repo::Repository;
use std::fs;

/// The commit whose pick has stopped: its author and date go into the new commit.
pub(crate) fn picked(repo: &Repository) -> CliResult<Option<Commit>> {
    match fs::read_to_string(repo.git_dir().join("CHERRY_PICK_HEAD")) {
        Ok(text) => {
            let id = arks_oid::Oid::from_hex(text.trim())?;
            Ok(Some(read_commit(repo, &id)?))
        }
        Err(_) => Ok(None),
    }
}

/// HEAD is not the commit that has stopped, so there is nothing to amend.
pub(crate) fn refuse_amend(repo: &Repository) -> CliResult<()> {
    for (file, what) in [("MERGE_HEAD", "merge"), ("CHERRY_PICK_HEAD", "cherry-pick")] {
        if repo.git_dir().join(file).is_file() {
            return Err(CliError::fatal(format!(
                "You are in the middle of a {what} -- cannot amend."
            )));
        }
    }
    Ok(())
}
