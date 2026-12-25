//! A cherry-pick or revert that waits while the user does something else: commits
//! by hand, resets, or goes to another branch.
//!
//! Cite: <https://git-scm.com/docs/git-cherry-pick#_sequencer_subcommands>

use super::{Op, Opts, failed, sequencer_dir, stopped_op};
use crate::cmd::switch_tree::commit_files;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, quiet, read_index};
use arks_oid::Oid;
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

/// Files with edits of the user that the pick would write over.
pub(super) fn edits_in_the_way(op: Op, mut dirty: Vec<String>) -> CliError {
    dirty.sort();
    let list: String = dirty.iter().map(|p| format!("\t{p}\n")).collect();
    CliError::Exit(
        128,
        format!(
            "error: Your local changes to the following files would be overwritten by merge:\n{list}Please commit your changes or stash them before you merge.\nAborting\nfatal: {} failed",
            op.name()
        ),
    )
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

/// The resolution of a stop is what `HEAD` has already: no commit is made of it,
/// not even with `--allow-empty` at the start.
pub(super) fn nothing_left(repo: &Repository, op: Op) -> CliResult<CliError> {
    crate::cmd::status_report::print_long_status(repo)?;
    Ok(match op {
        Op::Pick => CliError::Exit(
            1,
            "The previous cherry-pick is now empty, possibly due to conflict resolution.\nIf you wish to commit it anyway, use:\n\n    git commit --allow-empty\n\nOtherwise, please use 'git cherry-pick --skip'".into(),
        ),
        Op::Revert => CliError::silent(1),
    })
}

/// What the list that waits is made of: picks or reverts.
fn waiting_op(repo: &Repository) -> Option<Op> {
    let todo = fs::read_to_string(sequencer_dir(repo).join("todo")).ok()?;
    match todo.split_whitespace().next()? {
        "pick" | "p" => Some(Op::Pick),
        "revert" => Some(Op::Revert),
        _ => None,
    }
}

/// For `status`: the kind of the list that waits, and its command.
pub(crate) fn waiting(repo: &Repository) -> Option<(&'static str, &'static str)> {
    waiting_op(repo).map(|op| match op {
        Op::Pick => ("Cherry-pick", op.name()),
        Op::Revert => ("Revert", op.name()),
    })
}

/// Only one list at a time.
pub(super) fn refuse_second_list(repo: &Repository) -> CliResult<()> {
    if !sequencer_dir(repo).is_dir() {
        return Ok(());
    }
    let name = waiting_op(repo).unwrap_or(Op::Pick).name();
    let skip = match stopped_op(repo) {
        Some(_) => "--skip | ",
        None => "",
    };
    Err(CliError::Exit(
        128,
        format!(
            "error: {name} is already in progress\nhint: try \"git {name} (--continue | {skip}--abort | --quit)\"\nfatal: {name} failed"
        ),
    ))
}

/// Nothing is picked over a conflict that is still open.
pub(super) fn refuse_unmerged(repo: &Repository, op: Op) -> CliResult<()> {
    if read_index(repo)?.entries.iter().all(|e| e.stage() == 0) {
        return Ok(());
    }
    let doing = match op {
        Op::Pick => "Cherry-picking",
        Op::Revert => "Reverting",
    };
    Err(failed(
        op,
        &format!(
            "{doing} is not possible because you have unmerged files.\nhint: Fix them up in the work tree, and then use 'git add/rm <file>'\nhint: as appropriate to mark resolution and make a commit."
        ),
    ))
}

/// `revert --continue` does not go on with a list of picks, nor the other way.
pub(super) fn refuse_other_list(repo: &Repository, op: Op) -> CliResult<()> {
    match waiting_op(repo) {
        Some(other) if other != op => Err(failed(
            op,
            &format!("cannot {} during a {}.", op.name(), other.name()),
        )),
        _ => Ok(()),
    }
}

/// `--skip` when no commit is stopped: only if the user made none since.
pub(super) fn may_skip(repo: &Repository, op: Op) -> CliResult<()> {
    let name = op.name();
    if waiting_op(repo) != Some(op) {
        return Err(failed(op, &format!("no {name} in progress")));
    }
    if head_moved(repo) {
        return Err(failed(
            op,
            &format!(
                "there is nothing to skip\nhint: have you committed already?\nhint: try \"git {name} --continue\""
            ),
        ));
    }
    Ok(())
}

pub(super) fn set_orig_head(repo: &Repository, head: &Oid) -> CliResult<()> {
    let file = repo.git_dir().join("ORIG_HEAD");
    Ok(fs::write(file, format!("{}\n", head.to_hex()))?)
}

/// What `--continue` gives to `commit`: the message is there, without an editor.
pub(super) fn commit_args(o: &Opts) -> Vec<String> {
    let mut args = vec!["--no-edit".to_string(), "--cleanup=strip".to_string()];
    args.extend(o.sign_args.iter().cloned());
    if o.allow_empty_message {
        args.push("--allow-empty-message".into());
    }
    if crate::util::quiet() {
        args.push("--quiet".into());
    }
    args
}

pub(super) fn changes_in_the_way(op: Op) -> CliError {
    let name = op.name();
    CliError::Exit(
        128,
        format!(
            "error: your local changes would be overwritten by {name}.\nhint: commit your changes or stash them to proceed.\nfatal: {name} failed"
        ),
    )
}
