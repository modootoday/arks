//! Where the edits that `rebase --autostash` set aside are while the rebase runs: the file
//! `autostash` of its state directory names their commit. They are an entry of the stash only
//! after `--quit`, or when they do not apply.
//!
//! Cite: git-rebase(1), `--autostash` and `--quit`, <https://git-scm.com/docs/git-rebase>.

use crate::cmd::mail::plain_io;
use crate::cmd::merge_autostash;
use crate::cmd::pathspec_args::shown;
use crate::cmd::stash::{autostash_place, autostash_pop, autostash_set_aside};
use crate::error::CliResult;
use arks_repo::Repository;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const NOTE: &str = "autostash";

/// Set the edits aside, if there are any. Returns the state directory then, with nothing else
/// in it. Otherwise there is none, unless the edits are recorded and stay where they are.
pub(super) fn set_aside(dir: &Path) -> CliResult<Option<PathBuf>> {
    fs::create_dir_all(dir)?;
    let edited = autostash_set_aside(&dir.join(NOTE), || Ok(()));
    if !matches!(edited, Ok(true)) && !dir.join(NOTE).exists() {
        let _ = fs::remove_dir_all(dir);
    }
    Ok(edited?.then(|| dir.to_path_buf()))
}

/// Make the edits the newest entry of the stash, if there are any.
pub(super) fn put_into_stash(repo: &Repository, dir: &Path) -> CliResult<bool> {
    let note = dir.join(NOTE);
    if is_empty(&note) {
        fs::remove_file(&note)?;
        return Ok(is_newest_entry(repo));
    }
    warn_if_unreadable(repo, &note);
    merge_autostash::put_into_stash(repo, &note)
}

/// Bring the edits back, if there are any. The file stays until the rebase is over for
/// `--abort`: that one resets the work tree and brings back what the file names.
pub(super) fn bring_back(repo: &Repository, dir: &Path) -> CliResult<()> {
    let note = dir.join(NOTE);
    if !is_empty(&note) {
        warn_if_unreadable(repo, &note);
        merge_autostash::apply_from(repo, &note)?;
        return Ok(());
    }
    fs::remove_file(&note)?;
    if is_newest_entry(repo) {
        autostash_pop()?;
    }
    Ok(())
}

/// The edits are back and the rebase goes on.
pub(super) fn forget(dir: &Path) {
    let _ = fs::remove_file(dir.join(NOTE));
}

/// As in git, the rebase ends all the same. A merge that stopped says nothing then.
fn warn_if_unreadable(repo: &Repository, note: &Path) {
    if let Err(e) = fs::read(note)
        && e.kind() != ErrorKind::NotFound
    {
        warn_of_unreadable(repo, note, &e);
    }
}

/// Git's words for a file of the state directory that it cannot read.
pub(super) fn warn_of_unreadable(repo: &Repository, file: &Path, e: &std::io::Error) {
    let dir = Some(repo.git_dir()).filter(|dir| dir.ends_with(".git"));
    let top = dir.and_then(Path::parent);
    let short = top.and_then(|top| file.strip_prefix(top).ok());
    let place = shown(short.unwrap_or(file));
    eprintln!("warning: could not read '{place}': {}", plain_io(e));
}

fn is_empty(note: &Path) -> bool {
    fs::read_to_string(note).is_ok_and(|text| text.trim().is_empty())
}

/// arks 1.3.16 and 2.2.5 left the edits in the stash and an empty file here. Another entry on
/// top of them is one of the user's own.
fn is_newest_entry(repo: &Repository) -> bool {
    match autostash_place(repo) {
        Some(0) => return true,
        Some(n) => eprintln!(
            "warning: the edits that --autostash set aside are in stash@{{{n}}}\nhint: run \"git stash pop stash@{{{n}}}\" to bring them back"
        ),
        None => eprintln!(
            "warning: the edits that --autostash set aside are no longer in the stash\nhint: \"git fsck --lost-found\" lists the commits that nothing names"
        ),
    }
    false
}
