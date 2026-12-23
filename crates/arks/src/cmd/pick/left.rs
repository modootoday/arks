//! A cherry-pick or revert that waits while the user does something else: commits
//! by hand, resets, or goes to another branch.
//!
//! Cite: <https://git-scm.com/docs/git-cherry-pick#_sequencer_subcommands>

use super::{Op, sequencer_dir};
use crate::cmd::switch_tree::commit_files;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, quiet, read_index};
use arks_repo::Repository;
use std::fs;

const OPS: [(Op, &str); 2] = [(Op::Pick, "cherry picking"), (Op::Revert, "revert")];

/// The stopped commit is done or given up. The rest of the list still waits, so
/// the sequencer goes only when nothing comes after that commit.
pub(crate) fn leave(repo: &Repository, say: bool) {
    let git = repo.git_dir();
    let mut left = false;
    for (op, what) in OPS {
        if fs::remove_file(git.join(op.head_file())).is_ok() {
            left = true;
            if say {
                eprintln!("warning: cancelling a {what} in progress");
            }
        }
    }
    if left {
        let _ = fs::remove_file(git.join("MERGE_MSG"));
        let todo = fs::read_to_string(sequencer_dir(repo).join("todo")).unwrap_or_default();
        if todo.lines().count() <= 1 {
            let _ = fs::remove_dir_all(sequencer_dir(repo));
        }
    }
}

/// After `checkout`: what was stopped on the branch before does not go on here.
pub(crate) fn left_by_checkout(repo: &Repository) -> CliResult<()> {
    if read_index(repo)?.entries.iter().all(|e| e.stage() == 0) {
        leave(repo, !quiet());
    }
    Ok(())
}

/// `switch` does not leave a pick that waits, not even with `--discard-changes`.
pub(crate) fn refuse_switch(repo: &Repository) -> CliResult<()> {
    let git = repo.git_dir();
    if git.join("rebase-merge").is_dir() || git.join("rebase-apply").is_dir() {
        return Ok(());
    }
    for (op, doing) in [(Op::Pick, "cherry-picking"), (Op::Revert, "reverting")] {
        if git.join(op.head_file()).is_file() {
            return Err(CliError::fatal(format!(
                "cannot switch branch while {doing}\nConsider \"git {} --quit\" or \"git worktree add\".",
                op.name()
            )));
        }
    }
    Ok(())
}

/// Is `HEAD` somewhere else than where the sequence left it? Then the way back
/// would take a branch away from commits that the sequence did not make.
fn head_moved(repo: &Repository) -> bool {
    let left_at = fs::read_to_string(sequencer_dir(repo).join("abort-safety"));
    let head = repo.head_oid().ok().map(|h| h.to_hex());
    left_at.ok().as_deref().map(str::trim) != head.as_deref()
}

/// `--abort` when `HEAD` moved: only the sequence goes.
pub(super) fn stays_where_it_is(repo: &Repository) -> CliResult<bool> {
    let moved = head_moved(repo);
    if moved {
        eprintln!("warning: You seem to have moved HEAD. Not rewinding, check your HEAD!");
        fs::remove_dir_all(sequencer_dir(repo))?;
    }
    Ok(moved)
}

/// After a commit of the list, also when it stopped: `--continue` or the user may
/// have moved `HEAD` before it.
pub(super) fn note_head(picked: CliResult<()>) -> CliResult<()> {
    let noted = || head_is_ours(&open_repo()?);
    let noted = noted();
    picked.and(noted)
}

/// Record where the sequence leaves `HEAD`.
fn head_is_ours(repo: &Repository) -> CliResult<()> {
    if sequencer_dir(repo).is_dir()
        && let Ok(head) = repo.head_oid()
    {
        let head = format!("{}\n", head.to_hex());
        fs::write(sequencer_dir(repo).join("abort-safety"), head)?;
    }
    Ok(())
}

/// The rest of a list starts only from an index that is that of `HEAD`.
pub(super) fn refuse_staged(repo: &Repository, op: Op) -> CliResult<()> {
    let head = commit_files(repo, &repo.head_oid()?)?;
    let index = read_index(repo)?;
    let same = index.entries.len() == head.len()
        && index.entries.iter().all(|e| {
            let file = head.get(&e.path);
            e.stage() == 0 && file.is_some_and(|f| (f.oid, f.mode) == (e.oid, e.mode))
        });
    if same {
        return Ok(());
    }
    let name = op.name();
    Err(CliError::Exit(
        128,
        format!(
            "error: your local changes would be overwritten by {name}.\nhint: commit your changes or stash them to proceed.\nfatal: {name} failed"
        ),
    ))
}
