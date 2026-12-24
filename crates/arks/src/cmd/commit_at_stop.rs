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
    let dir = repo.git_dir();
    // A rebase that stops at a commit without changes names it in both files.
    let at = |file: &str| fs::read_to_string(dir.join(file)).ok();
    let of_rebase = dir.join("rebase-merge").is_dir()
        && at("CHERRY_PICK_HEAD").is_some_and(|c| at("REBASE_HEAD") == Some(c));
    let pick = if of_rebase { "rebase" } else { "cherry-pick" };
    for (file, what) in [("MERGE_HEAD", "merge"), ("CHERRY_PICK_HEAD", pick)] {
        if dir.join(file).is_file() {
            return Err(CliError::fatal(format!(
                "You are in the middle of a {what} -- cannot amend."
            )));
        }
    }
    Ok(())
}
