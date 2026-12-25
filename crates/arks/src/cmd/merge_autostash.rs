//! `merge --autostash`: where the user's edits are while a merge is stopped.
//!
//! A merge that ends puts them back. One that stops, for a conflict,
//! `--no-commit` or `--squash`, sets them aside in `MERGE_AUTOSTASH`: they stay
//! out of the merge commit, and whatever ends the merge brings them back.
//!
//! Cite: <https://git-scm.com/docs/git-merge#Documentation/git-merge.txt---autostash>

use crate::cmd::log_format::read_commit;
use crate::cmd::mail::plain_io;
use crate::cmd::shared::resolve_rev;
use crate::cmd::stash::{
    autostash_apply, autostash_pop, autostash_push_if, autostash_put, autostash_take,
};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Run `merge` with the edits stashed. `squash` says that it is a squash which
/// does not fast-forward: that one stops without a `MERGE_HEAD`.
///
/// There is one place for edits that wait. When those of a `--squash` are in it and
/// there are new ones, git 2.56 refuses; 2.43 drops the first.
pub(crate) fn around(squash: bool, merge: impl FnOnce() -> CliResult<()>) -> CliResult<()> {
    let repo = open_repo()?;
    let pushed = autostash_push_if(|| {
        if aside(&repo).is_file() {
            return Err(CliError::fatal(
                "update_ref failed for ref 'MERGE_AUTOSTASH': cannot lock ref 'MERGE_AUTOSTASH': reference already exists",
            ));
        }
        Ok(())
    })?;
    let result = merge();
    let stopped = has_stopped(&repo, squash, &result)?;
    if stopped && pushed {
        autostash_take(|edits| Ok(fs::write(aside(&repo), format!("{}\n", edits.to_hex()))?))?;
    }
    if stopped && aside(&repo).is_file() {
        println!("When finished, apply stashed changes with `git stash pop`");
    } else if pushed {
        drop(repo);
        autostash_pop()?;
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
    if let Some(edits) = read_note(repo, note)? {
        autostash_apply(repo, edits);
        fs::remove_file(note)?;
    }
    Ok(())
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
    let bytes = match fs::read(note) {
        Ok(bytes) => bytes,
        Err(e) => {
            if e.kind() != ErrorKind::NotFound {
                let place = shown(repo, note);
                eprintln!("warning: could not read '{place}': {}", plain_io(&e));
            }
            return Ok(None);
        }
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

/// As git names it: from the top of the work tree, `.git/…`.
fn shown(repo: &Repository, note: &Path) -> String {
    let dir = Some(repo.git_dir()).filter(|dir| dir.ends_with(".git"));
    let top = dir.and_then(Path::parent);
    let short = top.and_then(|top| note.strip_prefix(top).ok());
    short.unwrap_or(note).display().to_string()
}

fn aside(repo: &Repository) -> PathBuf {
    repo.git_dir().join("MERGE_AUTOSTASH")
}

fn has_conflict(repo: &Repository) -> CliResult<bool> {
    Ok(read_index(repo)?.entries.iter().any(|e| e.stage() != 0))
}
