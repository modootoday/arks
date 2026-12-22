//! `commit <path>`: which paths are staged, and when it is refused.
//!
//! Cite: <https://git-scm.com/docs/git-commit> (`--only`, `--include`).

use crate::error::CliError;

/// The operation in progress that a commit of named paths would cut short.
pub(super) fn partial_commit_blocker(git_dir: &std::path::Path) -> Option<&'static str> {
    let has = |name: &str| git_dir.join(name).exists();
    if has("MERGE_HEAD") {
        Some("merge")
    } else if has("CHERRY_PICK_HEAD") && !has("rebase-merge") && !has("rebase-apply") {
        Some("cherry-pick")
    } else {
        None
    }
}

pub(super) fn unmerged_files() -> CliError {
    CliError::Exit(
        128,
        "error: Committing is not possible because you have unmerged files.\nhint: Fix them up in the work tree, and then use 'git add/rm <file>'\nhint: as appropriate to mark resolution and make a commit.\nfatal: Exiting because of an unresolved conflict."
            .into(),
    )
}
