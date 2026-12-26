//! What stands in the way of a mail that is applied as it is.
//!
//! Cite: <https://git-scm.com/docs/git-am>, <https://git-scm.com/docs/git-apply> (`--index`).

use crate::cmd::replay_room::Room;
use crate::error::CliResult;
use crate::util::{read_index, work_tree};
use arks_object::FilePatch;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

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
    let work = work_tree(repo)?;
    let index = read_index(repo)?;
    let staged: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let tracked = |path: &str| head.contains_key(path) || staged.contains(path);
    let mut room = Room::that_keeps_ignored(&work, tracked);
    let (mut exists, mut not_written) = (Vec::new(), None);
    for (at, file) in files.iter().enumerate() {
        let mode = file.new_mode.unwrap_or(0o100644);
        let Some(path) = file.new_path.as_ref() else {
            continue;
        };
        if mode == 0o160000 || tracked(path) {
            continue;
        }
        let Some(way) = room.untracked_in_the_way(path, false) else {
            continue;
        };
        if way == *path {
            exists.push(format!(
                "error: {path}: already exists in working directory"
            ));
        } else if not_written.is_none() {
            let is_above = path.strip_prefix(&way).is_some_and(|p| p.starts_with('/'));
            let why = if is_above {
                "Not a directory"
            } else {
                "Directory not empty"
            };
            let is_first = files[..at].iter().all(|file| file.new_path.is_none());
            let error = format!("error: unable to write file '{path}' mode {mode:06o}: {why}");
            not_written = Some((error, is_first));
        }
    }
    let not_written = not_written.filter(|(_, is_first)| !(three_way && *is_first));
    if exists.is_empty() {
        return Ok(not_written.map(|(error, _)| error));
    }
    Ok((!three_way).then(|| exists.join("\n")))
}

/// Is there nothing in the directory `dir` but files that go, and `am` was not started in it?
pub(super) fn is_emptied(work: &Path, dir: &str, goes: &dyn Fn(&str) -> bool) -> bool {
    let place = work.join(dir);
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
