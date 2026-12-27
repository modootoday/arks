//! What git does not track, in the place of the files that a command writes: an ignored file
//! and an empty directory give way, an untracked file does not.
//!
//! Cite: <https://git-scm.com/docs/git-checkout> (`--overwrite-ignore`),
//! <https://git-scm.com/docs/git-merge#_pre_merge_checks>.

use crate::cmd::replay_room::Room;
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
    pub(crate) fn of<'a>(
        work: &Path,
        paths: impl Iterator<Item = &'a str>,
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
            let room = room.get_or_insert_with(|| Room::new(work, |p: &str| known(below.get(), p)));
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
