//! State of a submodule in the work tree, for the classic verbs.
//!
//! Primary: <https://git-scm.com/docs/gitsubmodules>.

use arks_index::IndexEntry;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Open a submodule repository anchored cleanly at `sub_dir` without walking up
/// into the superproject if `.git` is missing or broken.
pub(crate) fn open_submodule_repo(sub_dir: &Path) -> Option<Repository> {
    let dot_git = sub_dir.join(".git");
    if !dot_git.exists() {
        return None;
    }
    if dot_git.is_dir() {
        return Repository::open(&dot_git).ok();
    }
    if dot_git.is_file()
        && let Ok(text) = fs::read_to_string(&dot_git)
        && let Some(raw) = text.trim().strip_prefix("gitdir:")
    {
        let rel = PathBuf::from(raw.trim());
        let resolved = if rel.is_absolute() {
            rel
        } else {
            sub_dir.join(rel)
        };
        if resolved.is_dir() {
            return Repository::discover(sub_dir)
                .ok()
                .filter(|r| r.work_tree().is_some());
        }
    }
    None
}

/// Whether the entry at exactly `path` is a gitlink, the commit of a submodule.
pub(crate) fn index_entry_is_gitlink(entries: &[IndexEntry], path: &str) -> bool {
    entries
        .binary_search_by(|e| e.path.as_bytes().cmp(path.as_bytes()))
        .is_ok_and(|idx| entries[idx].mode == 0o160000)
}

/// Whether the directory `dir`, at `path`, is a submodule: a repository in the place of an
/// index entry. Its files belong to the submodule and are not untracked files here.
pub(crate) fn is_populated_submodule(dir: &Path, path: &str, indexed: &HashSet<String>) -> bool {
    indexed.contains(path) && fs::symlink_metadata(dir.join(".git")).is_ok()
}

/// What `add` stages for the gitlink `entry`: `Some(None)` when it stays as it is,
/// `Some(Some(_))` with the commit the submodule has checked out (git-add,
/// gitsubmodules(7)). `None`: no gitlink, or its directory is gone and the entry goes the way
/// of a deleted file.
pub(crate) fn staged_gitlink(work: &Path, entry: &IndexEntry) -> Option<Option<IndexEntry>> {
    let dir = work.join(&entry.path);
    if entry.mode != 0o160000 || !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let head = open_submodule_repo(&dir).and_then(|sub| sub.head_oid().ok());
    Some(head.filter(|head| *head != entry.oid).map(|head| {
        let mut staged = entry.clone();
        staged.oid = head;
        staged
    }))
}
