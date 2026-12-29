//! What git does not track, in the place of the files that a command writes: an ignored file
//! and an empty directory give way, an untracked file does not.
//!
//! Cite: <https://git-scm.com/docs/git-checkout> (`--overwrite-ignore`),
//! <https://git-scm.com/docs/git-merge#_pre_merge_checks>.

use crate::cmd::file_record::FileRecords;
use crate::cmd::merge_engine::{is_same_place, is_tracked_by_other_case, touched};
use crate::cmd::replay_room::{Room, non_directory_parent};
use crate::error::{CliError, CliResult};
use arks_index::{Index, IndexEntry};
use arks_oid::Oid;
use arks_repo::Repository;
use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write;
use std::fs;
use std::path::Path;

/// Files that would be written over or removed, and directories that would go with untracked files
/// in them.
#[derive(Default)]
pub(crate) struct InTheWay {
    pub(crate) files: BTreeSet<String>,
    pub(crate) dirs: BTreeSet<String>,
    pub(crate) removed: BTreeSet<String>,
}

impl InTheWay {
    /// Look for the files `paths`, which are in order. `known` says what the command itself takes
    /// away: `known(below, path)`, where `below` is one of `paths` when `path` lies under it.
    /// With `keeps_ignored` an ignored file does not give way.
    pub(crate) fn of<'a>(
        work: &Path,
        paths: impl Iterator<Item = &'a str>,
        keeps_ignored: bool,
        known: impl Fn(Option<&str>, &str) -> bool,
    ) -> Self {
        let mut found = Self::default();
        let below = Cell::new(None);
        let mut room = None;
        let mut open: Option<&str> = None;
        for path in paths {
            let dir = path.rsplit_once('/').map(|(dir, _)| dir);
            let there = fs::symlink_metadata(work.join(path)).ok();
            // Nothing stood in the way of the file before this one in the same directory.
            if there.is_none() && (dir.is_none() || dir == open) {
                continue;
            }
            let is_dir = there.is_some_and(|m| m.is_dir());
            below.set(is_dir.then_some(path));
            let room = room.get_or_insert_with(|| {
                let known = |p: &str| known(below.get(), p);
                match keeps_ignored {
                    true => Room::that_keeps_ignored(work, known),
                    false => Room::new(work, known),
                }
            });
            match room.untracked_in_the_way(path, false) {
                None => open = dir,
                Some(way) if is_dir && way.starts_with(path) => {
                    found.dirs.insert(path.to_owned());
                }
                Some(way) => drop(found.files.insert(way)),
            }
        }
        found
    }

    /// Look for `paths`, files that only the old commit has and the index no longer names. An
    /// ignored one stays, another one is in the way.
    pub(crate) fn look_for_removed(
        &mut self,
        repo: &Repository,
        work: &Path,
        index: &Index,
        records: FileRecords,
        paths: &[String],
    ) {
        let by_case = !paths.is_empty() && finds_any_case(repo);
        let is_as_staged = |e: &IndexEntry| touched(repo, work, e, records).is_ok_and(|is| !is);
        let mut room = Room::new(work, |path: &str| {
            by_case && in_any_case(work, index, path).is_some_and(is_as_staged)
        });
        for path in paths {
            match room.untracked_in_the_way(path, false) {
                Some(way) if way.starts_with(&format!("{path}/")) => {
                    self.dirs.insert(path.clone());
                }
                Some(way) => drop(self.removed.insert(way)),
                None => {}
            }
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.dirs.is_empty() && self.removed.is_empty()
    }

    /// git's text, without the word "error: " at its beginning. `by` is the command and `before`
    /// what the user is about to do.
    pub(crate) fn text(&self, edited: &[String], by: &str, before: &str) -> String {
        let list = |paths: &mut dyn Iterator<Item = &String>| {
            paths.fold(String::new(), |mut all, path| {
                let _ = writeln!(all, "\t{path}");
                all
            })
        };
        let mut parts = Vec::new();
        if !edited.is_empty() {
            parts.push(format!(
                "Your local changes to the following files would be overwritten by {by}:\n{}Please commit your changes or stash them before you {before}.\n",
                list(&mut edited.iter())
            ));
        }
        if !self.dirs.is_empty() {
            parts.push(format!(
                "Updating the following directories would lose untracked files in them:\n{}\n",
                list(&mut self.dirs.iter())
            ));
        }
        for (what, paths) in [("overwritten", &self.files), ("removed", &self.removed)] {
            if !paths.is_empty() {
                parts.push(format!(
                    "The following untracked working tree files would be {what} by {by}:\n{}Please move or remove them before you {before}.\n",
                    list(&mut paths.iter())
                ));
            }
        }
        format!("{}Aborting", parts.join("error: "))
    }
}

/// Whether git finds a file in the index by a name in another case. What stands in the place of a
/// file that only the old commit has is found there with this setting alone, also by its very
/// name, and is not in the way without an edit (measured, git 2.43.0 and 2.56.1).
/// Cite: <https://git-scm.com/docs/git-config> (`core.ignoreCase`).
pub(crate) fn finds_any_case(repo: &Repository) -> bool {
    crate::util::settings(repo).get_bool("core.ignorecase") == Some(true)
}

/// The entry of the file at `path`. One with the name in another case counts when both names lead
/// to the same file.
pub(crate) fn in_any_case<'a>(work: &Path, index: &'a Index, path: &str) -> Option<&'a IndexEntry> {
    let entries = || index.entries.iter().filter(|e| e.stage() == 0);
    let same =
        |e: &&IndexEntry| e.path.eq_ignore_ascii_case(path) && is_same_place(work, &e.path, path);
    entries()
        .find(|e| e.path == path)
        .or_else(|| entries().find(same))
}

/// `switch --discard-changes` gives up edits, not a file that git does not know: refuse to go to
/// `to` where one is in the way. An ignored file counts only with `keeps_ignored`. As with git,
/// the first path is named, and equal content does not help. Nothing is written outside of the
/// sparse patterns, so a new file there has nothing in its way.
/// Cite: <https://git-scm.com/docs/git-switch> (`--discard-changes`).
pub(crate) fn refuse_untracked(
    repo: &Repository,
    work: &Path,
    to: &Oid,
    keeps_ignored: bool,
) -> CliResult<()> {
    const SUBMODULE: u32 = 0o160000;
    let index = crate::util::read_index(repo)?;
    let known: HashMap<&str, u32> = index
        .entries
        .iter()
        .map(|e| (e.path.as_str(), e.mode))
        .collect();
    let files = crate::cmd::switch_tree::commit_files(repo, to)?;
    let outside = crate::cmd::marked::new_outside(repo, work, known.keys().copied(), &files)?;
    let is_dir = |path: &str| fs::symlink_metadata(work.join(path)).is_ok_and(|m| m.is_dir());
    let new = files
        .iter()
        .filter(|(path, file)| {
            !known.contains_key(path.as_str())
                && !outside.contains_key(*path)
                && !(file.mode == SUBMODULE && is_dir(path))
        })
        .map(|(path, _)| path.as_str());
    // A tracked file that goes, when a directory is in its place.
    let gone = known
        .iter()
        .filter(|(path, mode)| **mode != SUBMODULE && !files.contains_key(**path))
        .map(|(path, _)| *path)
        .filter(|path| is_dir(path) && non_directory_parent(work, path).is_none());
    let paths: BTreeSet<&str> = new.chain(gone).collect();
    let is_known = |_: Option<&str>, path: &str| known.contains_key(path);
    let found = InTheWay::of(work, paths.into_iter(), keeps_ignored, is_known);
    let text = match (found.files.first(), found.dirs.first()) {
        (None, None) => return Ok(()),
        (Some(file), dir) if dir.is_none_or(|dir| file < dir) => {
            format!("error: Untracked working tree file '{file}' would be overwritten by merge.")
        }
        (_, dir) => {
            let dir = dir.map_or("", String::as_str);
            format!("error: Updating '{dir}' would lose untracked files in it")
        }
    };
    Err(CliError::Exit(128, text))
}

/// Refuse to go from `from` to `to` when an ignored file, or another untracked one, is in the
/// way: `--no-overwrite-ignore`, and the first `pull` of a branch. As with git, the file is in
/// the way with equal content too. `by` and `before` are words of the message.
pub(crate) fn refuse_ignored(
    repo: &Repository,
    work: &Path,
    (from, to): (Option<&Oid>, &Oid),
    (by, before): (&str, &str),
) -> CliResult<()> {
    let index = crate::util::read_index(repo)?;
    let staged = |path: &str| {
        let at = |e: &arks_index::IndexEntry| e.path.as_bytes().cmp(path.as_bytes());
        index.entries.binary_search_by(at).is_ok()
    };
    let files = crate::cmd::switch_tree::commit_files(repo, to)?;
    let prior = index.entries.iter().map(|e| e.path.as_str());
    let outside = crate::cmd::marked::new_outside(repo, work, prior, &files)?;
    let old = match from {
        Some(from) => crate::cmd::switch_tree::commit_files(repo, from)?,
        None => Default::default(),
    };
    let gone: HashSet<&str> = old
        .keys()
        .filter(|path| !files.contains_key(*path))
        .map(String::as_str)
        .collect();
    let new: BTreeSet<&str> = files
        .iter()
        .filter(|(path, file)| old.get(*path) != Some(*file) && !staged(path))
        .filter(|(path, _)| !outside.contains_key(*path))
        .map(|(path, _)| path.as_str())
        .collect();
    let known = |below: Option<&str>, path: &str| {
        gone.contains(path)
            || (below.is_some() && staged(path))
            || is_tracked_by_other_case(work, path, &gone)
    };
    let in_the_way = InTheWay::of(work, new.into_iter(), true, known);
    if in_the_way.is_empty() {
        return Ok(());
    }
    Err(CliError::Msg(in_the_way.text(&[], by, before)))
}

/// The files staged below the directories that stand in the place of the new files `new`, when
/// the work tree has something else than what is staged. A file marked by `add -N` has nothing
/// staged. `known` are the files that the command has looked at already.
pub(crate) fn edited_below(
    repo: &Repository,
    work: &Path,
    index: &Index,
    new: &[&str],
    known: impl Fn(&str) -> bool,
) -> CliResult<Vec<String>> {
    let is_dir = |path: &&str| fs::symlink_metadata(work.join(path)).is_ok_and(|m| m.is_dir());
    let dirs: Vec<&str> = new.iter().copied().filter(is_dir).collect();
    let mut edited = Vec::new();
    if dirs.is_empty() {
        return Ok(edited);
    }
    let records = FileRecords::load(repo)?;
    let intent = crate::cmd::core::INTENT_TO_ADD;
    for dir in dirs {
        let below = format!("{dir}/");
        let first = index.entries.partition_point(|e| e.path < below);
        let staged = index.entries[first..].iter();
        for entry in staged.take_while(|e| e.path.starts_with(&below)) {
            if known(&entry.path) {
                continue;
            }
            let differs = if entry.flags_extended.is_some_and(|f| f & intent != 0) {
                fs::symlink_metadata(work.join(&entry.path)).is_ok()
            } else {
                touched(repo, work, entry, records)?
            };
            if differs {
                edited.push(entry.path.clone());
            }
        }
    }
    Ok(edited)
}
