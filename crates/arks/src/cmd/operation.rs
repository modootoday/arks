//! The commands that leave an operation which waits for the user: `switch`
//! refuses to, `checkout`, `reset` and `stash` end a merge, cherry-pick or
//! revert. State that stays behind would make the next commit a merge commit.
//!
//! Cite: <https://git-scm.com/docs/git-switch>,
//! <https://git-scm.com/docs/git-merge#Documentation/git-merge.txt---autostash>

use crate::error::{CliError, CliResult};
use crate::util::read_index;
use arks_index::Index;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// The user leaves a merge, cherry-pick or revert without its result; edits
/// that wait for its end become a stash entry. A rebase or `am` goes on.
pub(crate) fn end(repo: &Repository, say: bool) -> CliResult<()> {
    crate::cmd::pick::leave(repo, say);
    forget_merge(repo);
    crate::cmd::merge_autostash::keep_as_entry(repo)
}

/// Remove the state of a merge that has ended.
pub(crate) fn forget_merge(repo: &Repository) {
    for file in [
        "MERGE_HEAD",
        "MERGE_MSG",
        "MERGE_MODE",
        "AUTO_MERGE",
        "SQUASH_MSG",
    ] {
        let _ = fs::remove_file(repo.git_dir().join(file));
    }
}

/// `switch` does not leave a branch while an operation waits on it, not even
/// with `--discard-changes`. A bisect only gets a warning.
pub(crate) fn refuse_switch(repo: &Repository) -> CliResult<()> {
    let git = repo.git_dir();
    let (state, command) = if git.join("MERGE_HEAD").is_file() {
        ("while merging", "merge")
    } else if git.join("rebase-apply/applying").is_file() {
        ("in the middle of an am session", "am")
    } else if git.join("rebase-apply").is_dir() || git.join("rebase-merge").is_dir() {
        ("while rebasing", "rebase")
    } else if git.join("CHERRY_PICK_HEAD").is_file() {
        ("while cherry-picking", "cherry-pick")
    } else if git.join("REVERT_HEAD").is_file() {
        ("while reverting", "revert")
    } else if let Some(waiting) = sequence(&git.join("sequencer/todo")) {
        waiting
    } else {
        if git.join("BISECT_START").is_file() {
            eprintln!("warning: you are switching branch while bisecting");
        }
        return Ok(());
    };
    Err(CliError::fatal(format!(
        "cannot switch branch {state}\nConsider \"git {command} --quit\" or \"git worktree add\"."
    )))
}

/// The kind of a sequence that has commits left when none of them is stopped:
/// the user made the commit without `--continue`.
fn sequence(todo: &Path) -> Option<(&'static str, &'static str)> {
    let todo = fs::read_to_string(todo).ok()?;
    match todo.split_whitespace().next()? {
        "pick" | "p" => Some(("while cherry-picking", "cherry-pick")),
        "revert" => Some(("while reverting", "revert")),
        _ => None,
    }
}

/// A checkout that is not forced needs an index without conflicts.
pub(crate) fn refuse_unmerged(repo: &Repository) -> CliResult<()> {
    if list_unmerged(&read_index(repo)?) {
        return Err(CliError::Exit(
            1,
            "error: you need to resolve your current index first".into(),
        ));
    }
    Ok(())
}

/// The index has to have a tree; the paths in the way of that are listed.
pub(crate) fn refuse_conflicts(index: &Index) -> CliResult<()> {
    if list_unmerged(index) {
        return Err(CliError::silent(1));
    }
    Ok(())
}

/// Name the paths with a conflict, as `update-index --refresh` does.
fn list_unmerged(index: &Index) -> bool {
    let mut paths: Vec<&str> = index
        .entries
        .iter()
        .filter(|e| e.stage() != 0)
        .map(|e| e.path.as_str())
        .collect();
    paths.dedup();
    for path in &paths {
        println!("{path}: needs merge");
    }
    !paths.is_empty()
}
