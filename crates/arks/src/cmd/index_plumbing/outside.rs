//! `read-tree -u` in a sparse checkout: which files are written and which leave.
//!
//! Primary: <https://git-scm.com/docs/git-read-tree> ("SPARSE CHECKOUT"). What happens to a
//! file that is there although it is outside is measured with git 2.43.0 and 2.56.1.

use super::Blob;
use crate::cmd::marked::{Presence, presence};
use crate::cmd::sparse_checkout::{is_sparse, set_skip_worktree};
use crate::cmd::sparse_rules::SparseRules;
use crate::cmd::start_directory::remove_empty_parents;
use crate::cmd::switch_tree::has_entries_below;
use arks_index::IndexEntry;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub(super) struct Outside {
    rules: Option<SparseRules>,
    reset: bool,
    /// The new files that [`Self::take_out`] has found.
    taken: HashSet<String>,
}

impl Outside {
    /// `applies`: the command changes the work tree.
    pub(super) fn of(repo: &Repository, applies: bool, reset: bool) -> Self {
        let rules = (applies && is_sparse(repo)).then(|| SparseRules::of(repo));
        Self {
            rules: rules.flatten(),
            reset,
            taken: HashSet::new(),
        }
    }

    pub(super) fn is_outside(&self, work: &Path, path: &str) -> bool {
        (self.rules.as_ref()).is_some_and(|r| !r.includes_at(work, path))
    }

    /// Take the new files outside from `writes`: they are not written, and nothing has to make
    /// room for them. Nor do they get an entry where others are staged below them.
    pub(super) fn take_out(
        &mut self,
        work: &Path,
        result: &mut Vec<IndexEntry>,
        writes: &mut Vec<(String, Option<Blob>)>,
    ) {
        let mut taken = HashSet::new();
        writes.retain(|(path, to)| {
            let is_file = to.is_some_and(|b| b.mode != 0o160000);
            let stays = !is_file || !self.is_outside(work, path);
            if !stays {
                taken.insert(path.clone());
            }
            stays
        });
        if !self.reset {
            let above = taken
                .iter()
                .filter(|path| has_entries_below(result, path, |_| true));
            let above: HashSet<String> = above.cloned().collect();
            result.retain(|e| !above.contains(&e.path));
        }
        self.taken = taken;
    }

    /// What was not in the index stays as it is; the file of an entry outside leaves when the
    /// entry changes, and with `--reset` always. A file inside that is written
    /// is looked at from now on.
    pub(super) fn leave_out(
        &self,
        work: &Path,
        old: &[IndexEntry],
        result: &mut [IndexEntry],
        writes: &[(String, Option<Blob>)],
    ) {
        if self.rules.is_none() {
            return;
        }
        let known: HashSet<&str> = old.iter().map(|e| e.path.as_str()).collect();
        let written: HashSet<&str> = writes.iter().map(|(path, _)| path.as_str()).collect();
        let files = result
            .iter_mut()
            .filter(|e| e.stage() == 0 && e.mode != 0o160000);
        for e in files {
            if !self.is_outside(work, &e.path) {
                if e.is_skip_worktree() && written.contains(e.path.as_str()) {
                    set_skip_worktree(e, false);
                }
                continue;
            }
            let leaves =
                known.contains(e.path.as_str()) && (self.reset || self.taken.contains(&e.path));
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

/// An entry with the skip-worktree bit has no file by design.
pub(super) fn is_without_file(work: &Path, e: &IndexEntry) -> bool {
    e.is_skip_worktree() && matches!(presence(work, &e.path), Presence::Absent)
}
