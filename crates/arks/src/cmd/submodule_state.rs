//! State of a submodule in the work tree, for the classic verbs.
//!
//! Primary: <https://git-scm.com/docs/gitsubmodules>.

use arks_index::IndexEntry;
use arks_oid::Oid;
use arks_repo::Repository;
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

/// Write the gitlink `oid` to `dir`: a submodule is a directory here, and what it contains is
/// left alone. `false` when something else is in the way and `force` is not given.
pub(crate) fn write_gitlink_dir(
    dir: &Path,
    oid: &Oid,
    force: bool,
    create: bool,
) -> std::io::Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {
            let head = open_submodule_repo(dir).and_then(|sub| sub.head_oid().ok());
            Ok(force || head.is_none_or(|head| head == *oid))
        }
        Ok(_) if !force => Ok(false),
        Ok(_) => {
            fs::remove_file(dir)?;
            fs::create_dir(dir).map(|()| true)
        }
        Err(_) if create => fs::create_dir_all(dir).map(|()| true),
        Err(_) => Ok(true),
    }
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
