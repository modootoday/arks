//! `merge` and `pull` do not start over an operation that is not concluded.
//!
//! Cite: <https://git-scm.com/docs/git-merge#_pre_merge_checks>.

use crate::error::{CliError, CliResult};
use crate::util::read_index;
use arks_repo::Repository;

fn has_unmerged(repo: &Repository) -> CliResult<bool> {
    Ok(read_index(repo)?.entries.iter().any(|e| e.stage() != 0))
}

/// `reset --soft` and `--keep` leave a stopped merge alone.
pub(crate) fn refuse_reset(repo: &Repository, mode: &str) -> CliResult<()> {
    let leaves_it = matches!(mode, "soft" | "keep");
    if leaves_it && (repo.git_dir().join("MERGE_HEAD").is_file() || has_unmerged(repo)?) {
        return Err(CliError::fatal(format!(
            "Cannot do a {mode} reset in the middle of a merge."
        )));
    }
    Ok(())
}

fn refuse_unmerged(repo: &Repository, doing: &str) -> CliResult<()> {
    if !has_unmerged(repo)? {
        return Ok(());
    }
    Err(CliError::Exit(
        128,
        format!(
            "error: {doing} is not possible because you have unmerged files.\nhint: Fix them up in the work tree, and then use 'git add/rm <file>'\nhint: as appropriate to mark resolution and make a commit.\nfatal: Exiting because of an unresolved conflict."
        ),
    ))
}

pub(crate) fn refuse_merge(repo: &Repository) -> CliResult<()> {
    refuse_unmerged(repo, "Merging")?;
    for (file, what) in [("MERGE_HEAD", "merge"), ("CHERRY_PICK_HEAD", "cherry-pick")] {
        if repo.git_dir().join(file).is_file() {
            return Err(CliError::fatal(format!(
                "You have not concluded your {what} ({file} exists).\nPlease, commit your changes before you merge."
            )));
        }
    }
    Ok(())
}

/// Before `pull` fetches; what it runs then has its own check.
pub(crate) fn refuse_pull(repo: &Repository) -> CliResult<()> {
    refuse_unmerged(repo, "Pulling")?;
    if repo.git_dir().join("MERGE_HEAD").is_file() {
        return Err(CliError::Exit(
            128,
            "error: You have not concluded your merge (MERGE_HEAD exists).\nhint: Please, commit your changes before merging.\nfatal: Exiting because of unfinished merge."
                .into(),
        ));
    }
    Ok(())
}
