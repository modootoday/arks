//! State of a submodule in the work tree, for the classic verbs.
//!
//! Primary: <https://git-scm.com/docs/gitsubmodules>.

use arks_index::IndexEntry;
use arks_oid::Oid;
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

/// Refuse to remove the submodules among `targets` where a file stands in the place of one, or
/// where its `.git` names no repository, so that nobody can tell what is in it.
pub(crate) fn refuse_to_remove(
    work: &Path,
    entries: &[arks_index::IndexEntry],
    targets: &[String],
) -> crate::error::CliResult<()> {
    let links = gitlink_paths(entries);
    for path in targets.iter().filter(|t| links.contains(*t)) {
        let dir = work.join(path);
        let why = match fs::symlink_metadata(&dir) {
            Ok(meta) if !meta.is_dir() => format!("could not remove '{path}'"),
            Ok(_) if dir.join(".git").is_file() && open_submodule_repo(&dir).is_none() => {
                format!("not a git repository: {path}/.git")
            }
            _ => continue,
        };
        return Err(crate::error::CliError::fatal(why));
    }
    Ok(())
}

/// The paths of the submodules in an index.
pub(crate) fn gitlink_paths(entries: &[arks_index::IndexEntry]) -> HashSet<String> {
    let links = entries.iter().filter(|e| e.mode == 0o160000);
    links.map(|e| e.path.clone()).collect()
}

/// `switch --discard-changes` gives up edits, not a file that git does not know: refuse where
/// one stands in the place of a submodule of the commit `to`. An ignored file counts only with
/// `ignored_too`.
pub(crate) fn refuse_untracked(
    repo: &Repository,
    to: &str,
    ignored_too: bool,
) -> crate::error::CliResult<()> {
    let Ok(to) = crate::cmd::shared::resolve_rev(repo, &format!("{to}^{{commit}}")) else {
        return Ok(());
    };
    let work = crate::util::work_tree(repo)?;
    let known = crate::util::read_index(repo)?.entries;
    let files = crate::cmd::switch_tree::commit_files(repo, &to)?;
    let links = files.iter().filter(|(_, f)| f.mode == 0o160000);
    let mut taken: Vec<&String> = links
        .map(|(path, _)| path)
        .filter(|path| !known.iter().any(|e| e.path == **path))
        .filter(|path| in_directories(&work, path))
        .filter(|path| fs::symlink_metadata(work.join(path)).is_ok_and(|m| !m.is_dir()))
        .collect();
    if !ignored_too && !taken.is_empty() {
        let mut rules = crate::cmd::ignore::Ignore::new(&work);
        let mut ignored = |p: &str| {
            rules
                .matching_with_parents(p, false)
                .is_some_and(|m| m.excluded)
        };
        taken.retain(|path| !ignored(path));
    }
    taken.sort();
    taken.first().map_or(Ok(()), |path| {
        Err(crate::error::CliError::Exit(
            128,
            format!("error: Untracked working tree file '{path}' would be overwritten by merge."),
        ))
    })
}

/// Replace a file in the place of a submodule by a directory.
pub(crate) fn make_room<'a>(
    work: &Path,
    links: impl Iterator<Item = (&'a String, &'a Oid)>,
) -> std::io::Result<()> {
    for (path, oid) in links {
        let place = work.join(path);
        if in_directories(work, path) && fs::symlink_metadata(&place).is_ok_and(|m| !m.is_dir()) {
            write_gitlink_dir(&place, oid, true, true)?;
        }
    }
    Ok(())
}

/// Whether every parent of `path` in the work tree is a directory itself.
pub(crate) fn in_directories(work: &Path, path: &str) -> bool {
    let mut parents = path.match_indices('/').map(|(end, _)| &path[..end]);
    parents.all(|dir| fs::symlink_metadata(work.join(dir)).is_ok_and(|m| m.is_dir()))
}

/// Whether one of `paths` lies below `dir`.
pub(crate) fn any_below<'a>(dir: &str, mut paths: impl Iterator<Item = &'a String>) -> bool {
    paths.any(|p| p.strip_prefix(dir).is_some_and(|r| r.starts_with('/')))
}

/// Take the directory of a submodule that leaves the work tree away, when it is empty. What is
/// in it, or a file in its place, belongs to the user and stays, with git's warning; only a
/// file goes where a directory is `needed`. Whether the place is free now.
pub(crate) fn remove_gitlink_dir(work: &Path, path: &str, needed: bool) -> bool {
    use std::io::ErrorKind;
    let place = work.join(path);
    if !in_directories(work, path) {
        return false;
    }
    let why = match fs::symlink_metadata(&place) {
        Err(e) => return e.kind() == ErrorKind::NotFound,
        Ok(meta) if !meta.is_dir() => "Not a directory".to_string(),
        Ok(_) => match fs::remove_dir(&place) {
            Ok(()) => return true,
            Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => "Directory not empty".to_string(),
            Err(e) => e.to_string(),
        },
    };
    eprintln!("warning: unable to rmdir '{path}': {why}");
    needed && clear_place(work, path)
}

/// [`remove_gitlink_dir`] for the submodules among `changes` that are left out, before the rest
/// is written.
pub(crate) fn remove_gitlink_dirs<T>(
    work: &Path,
    links: &HashSet<String>,
    changes: &[(String, Option<T>)],
) {
    let new = || changes.iter().filter(|(_, v)| v.is_some()).map(|(p, _)| p);
    for (path, _) in changes
        .iter()
        .filter(|(p, v)| v.is_none() && links.contains(p))
    {
        remove_gitlink_dir(work, path, any_below(path, new()));
    }
}

/// `restore` from a source with the paths `source`, none of them the submodule at `path`.
pub(crate) fn restore_without<'a>(
    work: &Path,
    path: &str,
    source: impl Iterator<Item = &'a String>,
) {
    if any_below(path, source) {
        clear_place(work, path);
    } else {
        remove_gitlink_dir(work, path, false);
    }
}

/// Take away what stands at `path` itself where a directory has to be, as git does.
pub(crate) fn clear_place(work: &Path, path: &str) -> bool {
    let place = work.join(path);
    in_directories(work, path)
        && fs::symlink_metadata(&place).is_ok_and(|m| !m.is_dir())
        && (fs::remove_file(&place).is_ok() || fs::remove_dir(&place).is_ok())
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
