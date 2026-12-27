//! What git does not track, in the place of the files that a command writes: an ignored file
//! and an empty directory give way, an untracked file does not.
//!
//! Cite: <https://git-scm.com/docs/git-checkout> (`--overwrite-ignore`),
//! <https://git-scm.com/docs/git-merge#_pre_merge_checks>.

use crate::cmd::file_record::FileRecords;
use crate::cmd::merge_engine::touched;
use crate::cmd::replay_room::Room;
use crate::error::{CliError, CliResult};
use arks_index::Index;
use arks_oid::Oid;
use arks_repo::Repository;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs;
use std::path::Path;

/// Files that would be written over, and directories that would go with untracked files in them.
#[derive(Default)]
pub(crate) struct InTheWay {
    pub(crate) files: BTreeSet<String>,
    pub(crate) dirs: BTreeSet<String>,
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

    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.dirs.is_empty()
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
        if !self.files.is_empty() {
            parts.push(format!(
                "The following untracked working tree files would be overwritten by {by}:\n{}Please move or remove them before you {before}.\n",
                list(&mut self.files.iter())
            ));
        }
        format!("{}Aborting", parts.join("error: "))
    }
}

/// Refuse the first `pull` of a branch when a file that it writes has something untracked in its
/// place. Other than in a branch with commits, an ignored file is kept there. Measured with git
/// 2.43.0 and 2.56.1.
pub(crate) fn refuse_first_pull(repo: &Repository, work: &Path, to: &Oid) -> CliResult<()> {
    let index = crate::util::read_index(repo)?;
    let staged = |path: &str| {
        let at = |e: &arks_index::IndexEntry| e.path.as_bytes().cmp(path.as_bytes());
        index.entries.binary_search_by(at).is_ok()
    };
    let files = crate::cmd::switch_tree::commit_files(repo, to)?;
    let new: BTreeSet<&str> = files.keys().map(String::as_str).collect();
    let new = new.into_iter().filter(|path| !staged(path));
    let known = |below: Option<&str>, path: &str| below.is_some() && staged(path);
    let in_the_way = InTheWay::of(work, new, true, known);
    if in_the_way.is_empty() {
        return Ok(());
    }
    Err(CliError::Msg(in_the_way.text(&[], "merge", "merge")))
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
