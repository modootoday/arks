//! `merge --autostash`: where the user's edits are while a merge is stopped.
//!
//! A merge that ends puts them back. One that stops, for a conflict,
//! `--no-commit` or `--squash`, sets them aside in `MERGE_AUTOSTASH`: they stay
//! out of the merge commit, and whatever ends the merge brings them back.
//!
//! Cite: <https://git-scm.com/docs/git-merge#Documentation/git-merge.txt---autostash>

use crate::cmd::log_format::read_commit;
use crate::cmd::stash::{autostash_pop, autostash_push, autostash_put, autostash_take};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::PathBuf;

/// Run `merge` with the edits stashed. `squash` says that it is a squash which
/// does not fast-forward: that one stops without a `MERGE_HEAD`.
pub(crate) fn around(squash: bool, merge: impl FnOnce() -> CliResult<()>) -> CliResult<()> {
    // First the edits of a `--squash` that is not committed.
    keep_as_entry(&open_repo()?)?;
    if !autostash_push()? {
        return merge();
    }
    let result = merge();
    let repo = open_repo()?;
    let stopped = repo.git_dir().join("MERGE_HEAD").is_file()
        || (squash && (result.is_ok() || has_conflict(&repo)?));
    if stopped {
        let edits = autostash_take()?;
        fs::write(aside(&repo), format!("{}\n", edits.to_hex()))?;
        println!("When finished, apply stashed changes with `git stash pop`");
    } else {
        drop(repo);
        autostash_pop()?;
    }
    result
}

/// Run a merge while the edits of a `--squash` that is not committed may wait:
/// they become a stash entry, unless the merge could not even start.
pub(crate) fn after_a_squash(merge: impl FnOnce() -> CliResult<()>) -> CliResult<()> {
    let waiting = |repo: &Repository| fs::read_to_string(aside(repo)).ok();
    let before = waiting(&open_repo()?);
    let result = merge();
    let started = !matches!(result, Err(CliError::Exit(128, _)));
    let repo = open_repo()?;
    if started && before.is_some() && waiting(&repo) == before {
        keep_as_entry(&repo)?;
    }
    result
}

/// The merge is over, by a commit or an abort: the edits come back.
pub(crate) fn bring_back(repo: &Repository) -> CliResult<()> {
    if put_into_stash(repo)? {
        autostash_pop()?;
    }
    Ok(())
}

/// The merge was given up without its result: the edits become a stash entry.
pub(crate) fn keep_as_entry(repo: &Repository) -> CliResult<()> {
    if put_into_stash(repo)? {
        eprintln!(
            "Autostash exists; creating a new stash entry.\nYour changes are safe in the stash.\nYou can run \"git stash pop\" or \"git stash drop\" at any time."
        );
    }
    Ok(())
}

/// The file goes only after the entry is there. As in git, `gc` can have removed
/// the commit meanwhile; then there is nothing to put back.
fn put_into_stash(repo: &Repository) -> CliResult<bool> {
    let Ok(text) = fs::read_to_string(aside(repo)) else {
        return Ok(false);
    };
    let edits = Oid::from_hex(text.trim())?;
    let is_stash = read_commit(repo, &edits).is_ok_and(|c| c.parents.len() > 1);
    if !is_stash {
        let hex = edits.to_hex();
        eprintln!("fatal: '{hex}' is not a stash-like commit\nerror: cannot store {hex}");
        fs::remove_file(aside(repo))?;
        return Ok(false);
    }
    autostash_put(repo, edits)?;
    fs::remove_file(aside(repo))?;
    Ok(true)
}

fn aside(repo: &Repository) -> PathBuf {
    repo.git_dir().join("MERGE_AUTOSTASH")
}

fn has_conflict(repo: &Repository) -> CliResult<bool> {
    Ok(read_index(repo)?.entries.iter().any(|e| e.stage() != 0))
}
