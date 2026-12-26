//! `merge --autostash`: where the user's edits are while a merge is stopped.
//!
//! `MERGE_AUTOSTASH` names the commit that has them, from before the merge begins. A merge that
//! ends puts them back. When it stops, for a conflict, `--no-commit` or `--squash`, they stay
//! out of the merge commit, and whatever ends the merge brings them back.
//!
//! Cite: <https://git-scm.com/docs/git-merge#Documentation/git-merge.txt---autostash>

use crate::cmd::log_format::read_commit;
use crate::cmd::shared::{commit_signature, committer_signature, resolve_rev};
use crate::cmd::stash::{autostash_apply, autostash_put, autostash_set_aside};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::{Path, PathBuf};

/// Whether edits can be set aside: the commit with them needs an author and a committer.
pub(crate) fn has_person() -> bool {
    commit_signature().is_ok() && committer_signature().is_ok()
}

/// Run `merge` with the edits set aside. `squash` says that it is a squash which
/// does not fast-forward: that one stops without a `MERGE_HEAD`.
///
/// There is one place for edits that wait. When those of a `--squash` are in it and
/// there are new ones, git 2.56 refuses; 2.43 drops the first.
pub(crate) fn around(squash: bool, merge: impl FnOnce() -> CliResult<()>) -> CliResult<()> {
    let repo = open_repo()?;
    let note = aside(&repo);
    let edited = autostash_set_aside(&note, || {
        if note.is_file() {
            return Err(CliError::fatal(
                "update_ref failed for ref 'MERGE_AUTOSTASH': cannot lock ref 'MERGE_AUTOSTASH': reference already exists",
            ));
        }
        Ok(())
    })?;
    let result = merge();
    let stopped = has_stopped(&repo, squash, &result)?;
    if stopped && note.is_file() {
        println!("When finished, apply stashed changes with `git stash pop`");
    } else if edited {
        bring_back(&open_repo()?)?;
    }
    result
}

/// Run a merge while the edits of a `--squash` that is not committed may wait. A merge
/// that ends brings them back, one that stops lets them wait, and any other one makes a
/// stash entry of them, unless it could not even start.
pub(crate) fn after_a_squash(squash: bool, merge: impl FnOnce() -> CliResult<()>) -> CliResult<()> {
    let repo = open_repo()?;
    if !aside(&repo).is_file() {
        return merge();
    }
    let before = repo.head_oid().ok();
    let result = merge();
    let repo = open_repo()?;
    if matches!(result, Err(CliError::Exit(128, _))) || has_stopped(&repo, squash, &result)? {
        return result;
    }
    if repo.head_oid().ok() == before {
        keep_as_entry(&repo)?;
    } else {
        bring_back(&repo)?;
    }
    result
}

fn has_stopped(repo: &Repository, squash: bool, result: &CliResult<()>) -> CliResult<bool> {
    Ok(repo.git_dir().join("MERGE_HEAD").is_file()
        || (squash && result.is_ok())
        || has_conflict(repo)?)
}

/// The merge is over, by a commit or an abort: the edits come back.
pub(crate) fn bring_back(repo: &Repository) -> CliResult<()> {
    bring_back_from(repo, &aside(repo))
}

/// Bring back the edits that the file `note` names. The file goes only after they are there.
pub(crate) fn bring_back_from(repo: &Repository, note: &Path) -> CliResult<()> {
    if apply_from(repo, note)? {
        fs::remove_file(note)?;
    }
    Ok(())
}

/// Bring back the edits that the file `note` names, and leave the file. Says whether there
/// were any.
pub(crate) fn apply_from(repo: &Repository, note: &Path) -> CliResult<bool> {
    let edits = read_note(repo, note)?;
    if let Some(edits) = edits {
        autostash_apply(repo, edits);
    }
    Ok(edits.is_some())
}

/// Remove the state directory of a rebase whose edits are back. Without `head-name` no `--abort`
/// takes the state for a rebase and resets the work tree, so that file goes first.
pub(crate) fn remove_state(dir: &Path) -> CliResult<()> {
    let _ = fs::remove_file(dir.join("head-name"));
    Ok(fs::remove_dir_all(dir)?)
}

/// `merge --abort` was refused. git has taken the edits out by then and does not put
/// them back: the merge goes on without them.
pub(crate) fn forget(repo: &Repository) {
    let _ = fs::remove_file(aside(repo));
}

/// The merge was given up without its result: the edits become a stash entry.
pub(crate) fn keep_as_entry(repo: &Repository) -> CliResult<()> {
    if put_into_stash(repo, &aside(repo))? {
        say_kept();
    }
    Ok(())
}

pub(crate) fn say_kept() {
    eprintln!(
        "Autostash exists; creating a new stash entry.\nYour changes are safe in the stash.\nYou can run \"git stash pop\" or \"git stash drop\" at any time."
    );
}

/// Make the edits that the file `note` names the newest entry of the stash. The file goes only
/// after the entry is there.
pub(crate) fn put_into_stash(repo: &Repository, note: &Path) -> CliResult<bool> {
    let Some(edits) = read_note(repo, note)? else {
        return Ok(false);
    };
    let stored = autostash_put(repo, edits);
    fs::remove_file(note)?;
    Ok(stored)
}

/// The commit that the file `note` names. As in git, `gc` can have removed it meanwhile, or
/// the file can be damaged; then there is nothing to put back, and what was stopped can still
/// be ended.
fn read_note(repo: &Repository, note: &Path) -> CliResult<Option<Oid>> {
    let Ok(bytes) = fs::read(note) else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(&bytes);
    let name = text.trim();
    let Some(edits) = Oid::from_hex(name)
        .or_else(|_| resolve_rev(repo, name))
        .ok()
    else {
        eprintln!("error: cannot store {name}");
        fs::remove_file(note)?;
        return Ok(None);
    };
    let is_stash = read_commit(repo, &edits).is_ok_and(|c| c.parents.len() > 1);
    if !is_stash {
        let hex = edits.to_hex();
        eprintln!("fatal: '{hex}' is not a stash-like commit\nerror: cannot store {hex}");
        fs::remove_file(note)?;
        return Ok(None);
    }
    Ok(Some(edits))
}

fn aside(repo: &Repository) -> PathBuf {
    repo.git_dir().join("MERGE_AUTOSTASH")
}

fn has_conflict(repo: &Repository) -> CliResult<bool> {
    Ok(read_index(repo)?.entries.iter().any(|e| e.stage() != 0))
}
