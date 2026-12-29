//! `checkout` and `switch` in a work tree that has no index yet.
//!
//! After `clone --no-checkout` or `worktree add --no-checkout`, and when the index file is
//! lost, no file counts as checked out. All files of the commit are written then, also without
//! a branch name, and what lies in their place is not tracked. An index without entries is
//! something else: there each file is a staged deletion. Measured with git 2.43.0 and 2.56.1.

use super::SwitchOpts;
use crate::cmd::in_the_way::refuse_ignored;
use crate::cmd::merge_engine::{in_the_place_of, untracked_in_the_way};
use crate::cmd::replay_room::Room;
use crate::cmd::switch_goal::Goal;
use crate::cmd::switch_tree::{commit_files, two_way_switch};
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::fmt::Display;
use std::fs;
use std::path::Path;

/// Write the files of `to` and the index if there is no index. Says whether that was so. It is
/// refused, before anything is changed, when files or directories are in the way, or lie where
/// only `from` (HEAD) has a file. `keeps_ignored` is `--no-overwrite-ignore`, with or without
/// an index.
pub(super) fn first_checkout(
    repo: &Repository,
    work: &Path,
    from: Option<&Oid>,
    to: &Oid,
    keeps_ignored: bool,
) -> CliResult<bool> {
    if keeps_ignored {
        let words = ("checkout", "switch branches");
        refuse_ignored(repo, work, (from, to), words)?;
    }
    if fs::symlink_metadata(repo.index_path()).is_ok() {
        return Ok(false);
    }
    let files = commit_files(repo, to)?;
    let submodule = 0o160000;
    let mut untracked = untracked_in_the_way(repo, work, files.keys().map(String::as_str))?;
    // An ignored file gives way to a file only, not where a directory has to be.
    untracked.extend(files.iter().filter_map(|(path, file)| {
        let there = in_the_place_of(work, path)?;
        (there != path || file.mode == submodule).then_some(there)
    }));
    if !untracked.is_empty() {
        return Err(untracked_files("overwritten", &untracked));
    }
    let filled = |path: &str| {
        in_the_place_of(work, path).is_none()
            && fs::read_dir(work.join(path)).is_ok_and(|mut all| all.next().is_some())
    };
    let mut dirs: BTreeSet<&str> = files
        .iter()
        .filter(|(path, file)| file.mode != submodule && filled(path))
        .map(|(path, _)| path.as_str())
        .collect();
    let left = match from {
        Some(head) if head != to => commit_files(repo, head)?,
        _ => Default::default(),
    };
    let mut room = Room::new(work, |_: &str| false);
    let mut removed = BTreeSet::new();
    for (path, file) in left.iter().filter(|(path, _)| !files.contains_key(*path)) {
        let Some(there) = room.untracked_in_the_way(path, file.mode == submodule) else {
            continue;
        };
        if there.starts_with(&format!("{path}/")) {
            dirs.insert(path);
        } else {
            removed.insert(there);
        }
    }
    if !removed.is_empty() {
        return Err(untracked_files("removed", &removed));
    }
    if !dirs.is_empty() {
        let list: String = dirs.iter().map(|dir| format!("\t{dir}\n")).collect();
        return Err(CliError::Msg(format!(
            "Updating the following directories would lose untracked files in them:\n{list}\nAborting"
        )));
    }
    arks_remote::checkout_commit(repo, work, to)?;
    Ok(true)
}

fn untracked_files<T: Display>(what: &str, paths: &BTreeSet<T>) -> CliError {
    let list: String = paths.iter().map(|path| format!("\t{path}\n")).collect();
    CliError::Msg(format!(
        "The following untracked working tree files would be {what} by checkout:\n{list}Please move or remove them before you switch branches.\nAborting"
    ))
}

/// Take the index and the work tree from `from` (HEAD) to `to`. Gives the changes that are
/// carried over, as lines for the user.
pub(super) fn move_files(
    repo: &Repository,
    work: &Path,
    from: Option<&Oid>,
    to: &Oid,
    o: &SwitchOpts,
) -> CliResult<Vec<String>> {
    if first_checkout(repo, work, from, to, o.keeps_ignored)? {
        return Ok(Vec::new());
    }
    let goal = Goal {
        commit: to,
        merges: o.merges,
    };
    two_way_switch(repo, work, from, goal)
}
