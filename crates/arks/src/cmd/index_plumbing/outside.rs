//! `read-tree -u` in a sparse checkout: which files are written and which leave.
//!
//! Primary: <https://git-scm.com/docs/git-read-tree> ("SPARSE CHECKOUT"). What happens to a
//! file that is there although it is outside is measured with git 2.43.0 and 2.56.1.

use super::Blob;
use crate::cmd::marked::{Presence, are_present_files_looked_at, look_at_present_files, presence};
use crate::cmd::sparse_checkout::{is_sparse, set_skip_worktree};
use crate::cmd::sparse_rules::SparseRules;
use crate::cmd::start_directory::remove_empty_parents;
use crate::cmd::switch_tree::has_entries_below;
use arks_index::IndexEntry;
use arks_repo::Repository;
use std::cell::OnceCell;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// The form of the command.
#[derive(Clone, Copy)]
pub(super) struct How {
    /// `-u`
    pub(super) update: bool,
    /// `--reset`
    pub(super) reset: bool,
    pub(super) one_tree: bool,
}

pub(super) struct Outside {
    rules: Option<SparseRules>,
    how: How,
    /// `sparse.expectFilesOutsideOfPatterns`: files with the skip-worktree bit are not looked at,
    /// whatever is there.
    expected: bool,
    /// The entries with that bit whose edits do not count.
    left: HashSet<String>,
    /// The entries that lost the bit because a file is there, and never had one before.
    back: HashSet<String>,
    /// The new files that [`Self::take_out`] has found.
    taken: OnceCell<HashSet<String>>,
}

impl Outside {
    /// `work`: the work tree of a merge. The entries of files that are there lose the
    /// skip-worktree bit as [`look_at_present_files`] says.
    pub(super) fn of(
        repo: &Repository,
        work: Option<&Path>,
        how: How,
        entries: &mut [IndexEntry],
    ) -> Self {
        let mut found = Self {
            rules: None,
            how,
            expected: false,
            left: HashSet::new(),
            back: HashSet::new(),
            taken: OnceCell::new(),
        };
        let Some(work) = work.filter(|_| is_sparse(repo)) else {
            return found;
        };
        let marked = |e: &&IndexEntry| e.is_skip_worktree();
        let is_new = |e: &&IndexEntry| (e.mtime_sec, e.mtime_nsec, e.size) == (0, 0, 0);
        let names = |e: &IndexEntry| e.path.clone();
        found.back = entries
            .iter()
            .filter(marked)
            .filter(is_new)
            .map(names)
            .collect();
        look_at_present_files(repo, work, entries);
        for e in entries.iter().filter(marked) {
            found.back.remove(&e.path);
        }
        if !how.update {
            return found;
        }
        found.rules = SparseRules::of(repo);
        found.expected = !are_present_files_looked_at(repo);
        if found.expected || how.reset {
            let marked = entries.iter().filter(marked);
            let left = marked.filter(|e| {
                found.is_outside(work, &e.path)
                    && matches!(
                        presence(work, &e.path),
                        Presence::Absent | Presence::Present
                    )
            });
            found.left = left.map(names).collect();
        }
        found
    }

    fn is_outside(&self, work: &Path, path: &str) -> bool {
        (self.rules.as_ref()).is_some_and(|r| !r.includes_at(work, path))
    }

    /// Whether an edit of the file does not count.
    pub(super) fn leaves(&self, path: &str) -> bool {
        self.left.contains(path)
    }

    /// Whether the file counts as edited although it has the content of its entry.
    pub(super) fn has_come_back(&self, e: &IndexEntry) -> bool {
        self.back.contains(&e.path)
    }

    /// Take the new files outside from `writes`: they are not written, and nothing has to make
    /// room for them. Nor do they get an entry where others are staged below them. A file inside
    /// that was left out until now comes back.
    pub(super) fn take_out(
        &self,
        work: &Path,
        is_edited: &dyn Fn(&IndexEntry) -> bool,
        result: &mut Vec<IndexEntry>,
        writes: &mut Vec<(String, Option<Blob>)>,
    ) {
        if self.rules.is_none() {
            return;
        }
        let mut taken = HashSet::new();
        writes.retain(|(path, to)| match to {
            // Measured: with one tree the entry goes and the file stays.
            None => !(self.expected && self.how.one_tree && self.leaves(path)),
            Some(b) if b.mode != 0o160000 && self.is_outside(work, path) => {
                taken.insert(path.clone());
                false
            }
            Some(_) => true,
        });
        if !self.how.reset {
            let above = taken
                .iter()
                .filter(|path| has_entries_below(result, path, |_| true));
            let above: HashSet<String> = above.cloned().collect();
            result.retain(|e| !above.contains(&e.path));
        }
        let written: HashSet<&str> = writes.iter().map(|(path, _)| path.as_str()).collect();
        let mut back = Vec::new();
        for e in result.iter_mut().filter(|e| e.is_skip_worktree()) {
            if e.stage() != 0 || self.is_outside(work, &e.path) {
                continue;
            }
            set_skip_worktree(e, false);
            let is_gone = matches!(presence(work, &e.path), Presence::Absent);
            let is_file = e.mode != 0o160000 && !written.contains(e.path.as_str());
            if is_file && (is_gone || self.how.reset && is_edited(e)) {
                let (oid, mode) = (e.oid, e.mode);
                back.push((e.path.clone(), Some(Blob { oid, mode })));
            }
        }
        writes.extend(back);
        self.taken.get_or_init(|| taken);
    }

    /// The marks of the entries outside, after everything else has gone or was written. What was
    /// not in the index stays as it is. The file of an entry leaves when the entry changes, when it
    /// was not edited, and with `--reset` to one tree always.
    pub(super) fn leave_out(
        &self,
        work: &Path,
        is_edited: &dyn Fn(&IndexEntry) -> bool,
        old: &[IndexEntry],
        result: &mut [IndexEntry],
    ) {
        if self.rules.is_none() {
            return;
        }
        let known: HashSet<&str> = old.iter().map(|e| e.path.as_str()).collect();
        let files = result
            .iter_mut()
            .filter(|e| e.stage() == 0 && e.mode != 0o160000);
        for e in files.filter(|e| self.is_outside(work, &e.path)) {
            let is_known = known.contains(e.path.as_str());
            if self.expected && (self.leaves(&e.path) || !is_known) {
                set_skip_worktree(e, true);
                continue;
            }
            let leaves = is_known
                && (self.how.reset && self.how.one_tree
                    || self.taken.get().is_some_and(|t| t.contains(&e.path))
                    || !self.has_come_back(e) && !is_edited(e));
            let mark = match presence(work, &e.path) {
                Presence::Absent => true,
                Presence::Present if leaves => {
                    let file = work.join(&e.path);
                    let is_gone = fs::remove_file(&file).is_ok();
                    if is_gone {
                        remove_empty_parents(work, &file);
                    }
                    is_gone
                }
                _ => false,
            };
            set_skip_worktree(e, mark);
        }
    }
}
