//! What stands in the way of a mail that is applied as it is.
//!
//! Cite: <https://git-scm.com/docs/git-am>, <https://git-scm.com/docs/git-apply> (`--index`).

use crate::cmd::merge_engine::is_tracked_by_other_case;
use crate::cmd::replay_room::Room;
use crate::error::CliResult;
use crate::util::{read_index, work_tree};
use arks_object::FilePatch;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

const SUBMODULE: u32 = 0o160000;
const NOT_A_DIRECTORY: &str = "Not a directory";
const NOT_EMPTY: &str = "Directory not empty";

/// A new file of a mail that cannot be written.
struct Blocked {
    /// Its place in the mail.
    at: usize,
    error: String,
}

/// The errors for the new files of a mail that cannot be written, `None` when all can. An ignored
/// file is kept like any other untracked one. Nothing is changed here.
///
/// With `three_way` a merge can still make room for the file, and an ignored one gives way to it.
/// git does not come to that when it has written another file of the mail before (measured, git
/// 2.43.0 and 2.56.1): only then there is an error.
pub(super) fn errors(
    repo: &Repository,
    head: &HashMap<String, Oid>,
    files: &[FilePatch],
    three_way: bool,
) -> CliResult<Option<String>> {
    let (exists, blocked) = look(repo, head, files, true)?;
    let is_first = |at: usize| files[..at].iter().all(|file| file.new_path.is_none());
    let blocked = blocked.filter(|blocked| !(three_way && is_first(blocked.at)));
    if exists.is_empty() {
        return Ok(blocked.map(|blocked| blocked.error));
    }
    Ok((!three_way).then(|| exists.join("\n")))
}

/// The place in the mail of the file where git stops after it has begun to write. Without
/// `ignored` only an untracked file that is not ignored stops it.
pub(super) fn stops_at(
    repo: &Repository,
    head: &HashMap<String, Oid>,
    files: &[FilePatch],
    ignored: bool,
) -> CliResult<Option<usize>> {
    let (exists, blocked) = look(repo, head, files, ignored)?;
    Ok(blocked
        .filter(|_| exists.is_empty())
        .map(|blocked| blocked.at))
}

/// A file that is not tracked, ignored or not, and that a submodule of the mail would replace:
/// one in the directory of the submodule, or one above it.
pub(super) fn below_a_submodule(
    repo: &Repository,
    head: &HashMap<String, Oid>,
    files: &[FilePatch],
) -> CliResult<Option<String>> {
    let work = work_tree(repo)?;
    let mut room = Room::that_keeps_ignored(&work, |path: &str| head.contains_key(path));
    let added = files
        .iter()
        .filter(|file| file.new_mode == Some(SUBMODULE))
        .filter_map(|file| file.new_path.as_ref())
        .filter(|path| !head.contains_key(*path));
    for path in added {
        let way = room.untracked_in_the_way(path, false);
        let is_file = way.as_ref() == Some(path) && !work.join(path).is_dir();
        if way.is_some() && !is_file {
            return Ok(way);
        }
    }
    Ok(None)
}

/// The errors for new files where a file is, and the first one without room for another reason.
/// With `ignored` an ignored file is in the way too.
fn look(
    repo: &Repository,
    head: &HashMap<String, Oid>,
    files: &[FilePatch],
    ignored: bool,
) -> CliResult<(Vec<String>, Option<Blocked>)> {
    let work = work_tree(repo)?;
    let index = read_index(repo)?;
    let staged: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let tracked = |path: &str| head.contains_key(path) || staged.contains(path);
    let leaves: HashSet<&str> = files.iter().filter_map(|f| f.old_path.as_deref()).collect();
    let mut room = if ignored {
        Room::that_keeps_ignored(&work, tracked)
    } else {
        Room::new(&work, tracked)
    };
    let (mut exists, mut blocked) = (Vec::new(), None);
    for (at, file) in files.iter().enumerate() {
        let mode = file.new_mode.unwrap_or(0o100644);
        let Some(path) = file.new_path.as_ref() else {
            continue;
        };
        if tracked(path) {
            continue;
        }
        let untracked = room.untracked_in_the_way(path, false);
        if mode == SUBMODULE && (untracked.as_ref() != Some(path) || work.join(path).is_dir()) {
            continue;
        }
        // Where the file system ignores case, the file that gets the name is in the way itself.
        if untracked.as_ref() == Some(path) || is_tracked_by_other_case(&work, path, &staged) {
            exists.push(format!(
                "error: {path}: already exists in working directory"
            ));
            continue;
        }
        let why = match untracked {
            Some(way) if path.strip_prefix(&way).is_some_and(|p| p.starts_with('/')) => {
                Some(NOT_A_DIRECTORY)
            }
            Some(_) => Some(NOT_EMPTY),
            None if ignored => what_stays(&work, path, &leaves),
            None => None,
        };
        if let (Some(why), None) = (why, &blocked) {
            let error = format!("error: unable to write file '{path}' mode {mode:06o}: {why}");
            blocked = Some(Blocked { at, error });
        }
    }
    Ok((exists, blocked))
}

/// Why there is no room for the new file `path` once the files that the mail names are gone: a
/// file of ours above it, or a directory in its place that is not empty then. An empty directory
/// below that one counts.
fn what_stays(work: &Path, path: &str, leaves: &HashSet<&str>) -> Option<&'static str> {
    for (end, _) in path.match_indices('/') {
        let above = &path[..end];
        let found = work.join(above).symlink_metadata();
        if found.is_ok_and(|found| found.is_file()) {
            return (!leaves.contains(above)).then_some(NOT_A_DIRECTORY);
        }
    }
    let place = work.join(path);
    let is_dir = place.symlink_metadata().is_ok_and(|found| found.is_dir());
    let is_filled =
        is_dir && fs::read_dir(&place).is_ok_and(|mut entries| entries.next().is_some());
    (is_filled && !has_only(&place, path, &|path| leaves.contains(path))).then_some(NOT_EMPTY)
}

/// Is there nothing in the directory `dir` but files that go, and `am` was not started in it? An
/// empty directory goes also when `am` was started there.
pub(super) fn is_emptied(work: &Path, dir: &str, goes: &dyn Fn(&str) -> bool) -> bool {
    let place = work.join(dir);
    if fs::read_dir(&place).is_ok_and(|mut entries| entries.next().is_none()) {
        return true;
    }
    let here = std::env::current_dir().and_then(fs::canonicalize);
    let is_here =
        here.is_ok_and(|here| fs::canonicalize(&place).is_ok_and(|place| here.starts_with(place)));
    !is_here && has_only(&place, dir, goes)
}

fn has_only(place: &Path, dir: &str, goes: &dyn Fn(&str) -> bool) -> bool {
    let Ok(entries) = fs::read_dir(place) else {
        return false;
    };
    let mut is_empty = true;
    for entry in entries {
        is_empty = false;
        let Ok(entry) = entry else { return false };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return false;
        };
        let path = format!("{dir}/{name}");
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !(if is_dir {
            has_only(&entry.path(), &path, goes)
        } else {
            goes(&path)
        }) {
            return false;
        }
    }
    !is_empty
}
