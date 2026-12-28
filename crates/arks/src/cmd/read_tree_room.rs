//! What `read-tree -u` would lose in the work tree, looked at before anything is changed.
//!
//! A file of the new tree can stand where a directory is, or the other way round. Measured with
//! git 2.43.0 and 2.56.1. Primary: <https://git-scm.com/docs/git-read-tree> (`-u`, `--reset`,
//! "Two Tree Merge").

use crate::cmd::ignore::Ignore;
use crate::cmd::index_plumbing::Blob;
use crate::cmd::merge_engine::{in_the_place_of, untracked_in_the_way};
use crate::cmd::start_directory;
use crate::error::{CliError, CliResult};
use arks_index::{CE_INTENT_TO_ADD, Index, IndexEntry};
use arks_repo::Repository;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::Path;

const GITLINK: u32 = 0o160000;

/// The mode of the new file at a path, or `None` for a file that goes.
type Change<'a> = (&'a str, Option<u32>);

/// Refuse the command, or take the entries in the way of a new file or directory out of `result`,
/// the new index, and add them to `writes`. They are in neither tree, so that no change of a tree
/// speaks of them. `unedited` refuses an entry whose file was edited. Untracked files are given up
/// with `reset`; the directory that the command was started in never is.
pub(super) fn make_room(
    repo: &Repository,
    work: &Path,
    old: &Index,
    result: &mut Vec<IndexEntry>,
    writes: &mut Vec<(String, Option<Blob>)>,
    reset: bool,
    unedited: &dyn Fn(&IndexEntry) -> CliResult<()>,
) -> CliResult<()> {
    let changes: Vec<Change> = writes
        .iter()
        .map(|(path, blob)| (path.as_str(), blob.map(|b| b.mode)))
        .collect();
    let mut leave = HashSet::new();
    let changed: HashSet<&str> = changes.iter().map(|(path, _)| *path).collect();
    let new: HashSet<&str> = changes.iter().filter_map(new_path).collect();
    let new_dirs: HashSet<&str> = new.iter().flat_map(|path| parents(path)).collect();
    let other = old.entries.iter().filter(|e| e.stage() == 0);
    for e in other.filter(|e| !changed.contains(e.path.as_str())) {
        let place = fs::symlink_metadata(work.join(&e.path));
        if new_dirs.contains(e.path.as_str()) {
            if !reset && place.is_ok_and(|m| !m.is_dir()) {
                return Err(overwritten(&e.path));
            }
            leave.insert(e.path.clone());
            continue;
        }
        // With `reset` the merge has decided between the two.
        let file = parents(&e.path).find(|dir| !reset && new.contains(dir));
        let Some(file) = file else { continue };
        let is_intent = e.flags_extended.is_some_and(|f| f & CE_INTENT_TO_ADD != 0);
        // Never both names in the index: `write-tree` would refuse it.
        let is_gone = fs::symlink_metadata(work.join(file)).is_err();
        if is_gone || is_intent && place.is_ok() {
            return Err(CliError::Exit(
                128,
                format!("error: Entry '{}' not uptodate. Cannot merge.", e.path),
            ));
        }
        if e.mode != GITLINK {
            unedited(e)?;
        }
        leave.insert(e.path.clone());
    }
    if !reset {
        keep_untracked(repo, work, old, &changes)?;
    }
    keep_start_directory(work, old, &changes)?;
    result.retain(|e| !leave.contains(&e.path));
    writes.extend(leave.into_iter().map(|path| (path, None)));
    Ok(())
}

fn new_path<'a>((path, mode): &Change<'a>) -> Option<&'a str> {
    mode.map(|_| *path)
}

/// The directories on the way to `path`.
pub(super) fn parents(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(end, _)| &path[..end])
}

/// Ignored files and empty directories are not in the way.
fn keep_untracked(
    repo: &Repository,
    work: &Path,
    old: &Index,
    changes: &[Change],
) -> CliResult<()> {
    let known: HashSet<&str> = old.entries.iter().map(|e| e.path.as_str()).collect();
    let links: HashSet<&str> = old
        .entries
        .iter()
        .filter(|e| e.mode == GITLINK)
        .map(|e| e.path.as_str())
        .collect();
    let new: Vec<&str> = changes
        .iter()
        .filter(|(path, mode)| mode.is_some_and(|m| m != GITLINK) && !known.contains(path))
        .map(|(path, _)| *path)
        .collect();
    let files = untracked_in_the_way(repo, work, new.iter().copied())?;
    let mut rules = Ignore::new(work);
    let mut dirs = BTreeSet::new();
    let gone = changes.iter().filter(|(path, mode)| {
        // A submodule that goes takes nothing along.
        mode.is_none() && !links.contains(path)
    });
    for path in new.iter().copied().chain(gone.map(|(path, _)| *path)) {
        let place = work.join(path);
        if in_the_place_of(work, path).is_none()
            && fs::symlink_metadata(&place).is_ok_and(|m| m.is_dir())
            && holds_untracked(&place, path, [&known, &links], &mut rules)?
        {
            dirs.insert(path);
        }
    }
    match (files.first(), dirs.first()) {
        (Some(file), dir) if dir.is_none_or(|dir| file < dir) => Err(overwritten(file)),
        (_, Some(dir)) => Err(CliError::Exit(
            128,
            format!("error: Updating '{dir}' would lose untracked files in it"),
        )),
        _ => Ok(()),
    }
}

fn overwritten(file: &str) -> CliError {
    let text =
        format!("error: Untracked working tree file '{file}' would be overwritten by merge.");
    CliError::Exit(128, text)
}

/// Is there a file in `dir`, the directory `name`, that is not one of `known` and not ignored?
/// What is in one of the submodules `links` belongs to it.
fn holds_untracked(
    dir: &Path,
    name: &str,
    [known, links]: [&HashSet<&str>; 2],
    rules: &mut Ignore,
) -> io::Result<bool> {
    let ignored = rules.matching_with_parents(name, true);
    if links.contains(name) || ignored.is_some_and(|m| m.excluded) {
        return Ok(false);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let below = format!("{name}/{}", entry.file_name().to_string_lossy());
        let other = if entry.file_type()?.is_dir() {
            holds_untracked(&entry.path(), &below, [known, links], rules)?
        } else {
            !known.contains(below.as_str()) && !rules.is_ignored(&below, false)
        };
        if other {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Refused when only one of the new tree and the index has a file in the place of the directory
/// that the command was started in. When both have one, the directory is in the way and goes. Nor
/// is it refused for a directory below or above that place.
fn keep_start_directory(work: &Path, old: &Index, changes: &[Change]) -> CliResult<()> {
    let Some(start) = start_directory::place(work) else {
        return Ok(());
    };
    let Some((_, mode)) = changes.iter().find(|(path, _)| *path == start) else {
        return Ok(());
    };
    let comes = mode.is_some_and(|m| m != GITLINK);
    let known = old
        .entries
        .iter()
        .any(|e| e.path == start && e.mode != GITLINK);
    if comes == known {
        return Ok(());
    }
    Err(start_directory::refusal(&start))
}
