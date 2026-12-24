//! How `git stash push [--] <pathspec>...` takes the changes out of the index and the work tree
//! once the entry is stored.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`push`, `--keep-index`). The order of the steps
//! and what each refuses is measured with git 2.43.0 and 2.56.1: the selected files go into the
//! index as they are, what then differs from `HEAD` is undone in the index and in the work tree,
//! and with `--keep-index` the selected paths come back from the index that was stashed. A step
//! that is refused leaves the result of the steps before it. The entry stays in every case.

use super::selected::{kind, unknown_to_git, untracked_kind};
use super::untracked;
use super::work_tree_entry::{new_entry, work_tree_entry};
use super::{PushOpts, checkout_blob, stash_repo_flags};
use crate::cmd::attr::EolConfig;
use crate::cmd::marked::{is_marked, look_at_present_files};
use crate::cmd::pathspec::{Everything, Kind, Pathspec, Selection};
use crate::cmd::pathspec_args;
use crate::error::{CliError, CliResult};
use crate::util::{read_index, write_index};
use arks_index::{CE_VALID, Index, IndexEntry};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

type Sides = HashMap<String, (Oid, u32)>;

/// The entries of the index by their paths.
type Entries = BTreeMap<String, IndexEntry>;

pub(super) fn undo(
    repo: &mut Repository,
    work: &Path,
    o: &PushOpts,
    head: &Sides,
) -> CliResult<()> {
    let mut index = read_index(repo)?;
    let stashed = index.clone();
    // Read before anything is removed: that can take the start directory away.
    let spec = pathspec_args::read_again_at_top(work, &o.pathspecs, Everything::WorkTree)?;
    let new = untracked::list(work, &index.entries, o.untracked)?;
    let (added, matched) = choose(repo, work, &index, &new, head, &spec)?;

    let mut now: Entries = by_path(&index);
    let changed = add(repo, work, &mut now, &added)?;
    let differs = |path: &&String| side(now.get(*path)) != head.get(*path).copied();
    let undone: Vec<&String> = matched.iter().filter(differs).collect();
    let eol_cfg = EolConfig::load(repo.common_dir());
    let refusal = refusal(repo, work, &now, &undone, &eol_cfg)?;
    if refusal.is_none() {
        // What is not in `HEAD` goes first, and makes room.
        let known = |path: &&String| head.contains_key(*path);
        let (old, new): (Vec<&String>, Vec<&String>) = undone.iter().copied().partition(known);
        for path in new.into_iter().chain(old) {
            let entry = checkout_blob(repo, work, path, head.get(path).copied(), &eol_cfg)?;
            put_entry(&mut now, path, entry);
        }
    }
    if changed || refusal.is_none() {
        index.entries = now.into_values().collect();
        write_index(repo, &index)?;
    }
    if let Some(refusal) = refusal {
        return Err(CliError::Exit(128, refusal));
    }
    if o.keep_index {
        keep_index(repo, work, &stashed, Some(&spec))?;
    }
    Ok(())
}

/// The files that go into the index, and all paths that the arguments match. Refused when an
/// argument finds neither a path of the index nor an untracked file.
fn choose(
    repo: &Repository,
    work: &Path,
    index: &Index,
    new: &[String],
    head: &Sides,
    spec: &Pathspec,
) -> CliResult<(HashSet<String>, Vec<String>)> {
    let attributes = pathspec_args::attributes(repo, work, index);
    let mut paths: BTreeMap<&str, Kind> = new.iter().map(|p| untracked_kind(p)).collect();
    paths.extend(index.entries.iter().map(|e| (&*e.path, kind(e.mode))));
    let skipped: HashSet<&str> = index
        .entries
        .iter()
        .filter(|e| e.is_skip_worktree())
        .map(|e| &*e.path)
        .collect();
    let mut selection = spec.clone().selection();
    let mut with_skipped = spec.clone().selection();
    let mut added = HashSet::new();
    for (path, kind) in &paths {
        with_skipped.take(path, *kind, &attributes);
        if !skipped.contains(path) && selection.take(path, *kind, &attributes) {
            added.insert(path.to_string());
        }
    }
    // A directory that is there is accepted without a path to record in it.
    let without = with_skipped.without_a_path();
    let without: HashSet<String> = without.into_iter().map(str::to_string).collect();
    with_skipped.accept(|name| work.join(name).is_dir());
    if let Some(arg) = with_skipped.without_a_path().first() {
        return Err(CliError::fatal(format!(
            "pathspec '{arg}' did not match any files"
        )));
    }
    let mut only_skipped = selection.without_a_path();
    only_skipped.retain(|arg| !without.contains(*arg));
    if !only_skipped.is_empty() {
        let text = pathspec_args::sparse_path_message(&only_skipped);
        return Err(CliError::Exit(128, text));
    }
    for (path, (_, mode)) in head {
        paths.entry(path).or_insert(kind(*mode));
    }
    let matched = paths
        .into_iter()
        .filter(|(path, kind)| spec.matches(path, *kind, &attributes))
        .map(|(path, _)| path.to_string());
    Ok((added, matched.collect()))
}

/// Put the files as they are into `now`. Whether that changed anything.
fn add(
    repo: &mut Repository,
    work: &Path,
    now: &mut Entries,
    added: &HashSet<String>,
) -> CliResult<bool> {
    let eol_cfg = EolConfig::load(repo.common_dir());
    let flags = stash_repo_flags(repo);
    let mut changed = false;
    for path in added {
        let known = now.get(path).cloned();
        if known.as_ref().is_some_and(is_marked) {
            continue;
        }
        let Some(e) = known.clone().or_else(|| new_entry(repo, work, path)) else {
            continue;
        };
        let found = work_tree_entry(repo, work, &e, false, &eol_cfg, flags)?;
        changed |= side(found.entry.as_ref()) != side(known.as_ref());
        put_entry(now, path, found.entry);
    }
    Ok(changed)
}

/// Why the changes cannot be undone. A file that is marked with `--assume-unchanged` or
/// `--skip-worktree` was not looked at so far: an edit of it is in no entry, and stays.
fn refusal(
    repo: &mut Repository,
    work: &Path,
    now: &Entries,
    undone: &[&String],
    eol_cfg: &EolConfig,
) -> CliResult<Option<String>> {
    if undone.is_empty() {
        let text = "error: No valid patches in input (allow with \"--allow-empty\")";
        return Ok(Some(text.to_string()));
    }
    let flags = stash_repo_flags(repo);
    let mut lines = Vec::new();
    // Git writes these lines from the last path to the first.
    for path in undone.iter().rev() {
        let Ok(meta) = work.join(path).symlink_metadata() else {
            continue;
        };
        match now.get(*path) {
            None if !meta.is_dir() => {
                lines.push(format!(
                    "error: {path}: already exists in working directory"
                ));
            }
            Some(e) if is_marked(e) => {
                let mut unmarked = e.clone();
                (unmarked.mtime_sec, unmarked.mtime_nsec) = (0, 0);
                let found = work_tree_entry(repo, work, &unmarked, false, eol_cfg, flags)?;
                if side(found.entry.as_ref()) != side(Some(e)) {
                    lines.push(format!("error: {path}: does not match index"));
                }
            }
            _ => {}
        }
    }
    Ok((!lines.is_empty()).then(|| lines.join("\n")))
}

/// Bring the index back that was stashed, and the selected files (all without `spec`) as they
/// are in it.
pub(super) fn keep_index(
    repo: &Repository,
    work: &Path,
    stashed: &Index,
    spec: Option<&Pathspec>,
) -> CliResult<()> {
    let eol_cfg = EolConfig::load(repo.common_dir());
    let attributes = pathspec_args::attributes(repo, work, stashed);
    let mut entries = by_path(stashed);
    let mut now = read_index(repo)?;
    look_at_present_files(repo, work, &mut now.entries);
    let now = by_path(&now);
    let mut paths = now.clone();
    paths.extend(entries.clone());
    let mut selection = spec.map(|spec| spec.clone().selection());
    let mut back = Vec::new();
    for (path, e) in paths {
        let taken = |s: &mut Selection| s.take(&path, kind(e.mode), &attributes);
        if selection.as_mut().is_none_or(taken) {
            back.push(path);
        }
    }
    if let Some(unknown) = selection.as_ref().and_then(unknown_to_git) {
        return Err(CliError::Exit(128, unknown));
    }
    // What goes away makes room first: a file can stand where a directory was.
    back.sort_by_key(|path| entries.contains_key(path));
    for path in back {
        let mark = now.get(&path).filter(|e| is_marked(e));
        let mark = mark.filter(|e| side(Some(e)) == side(entries.get(&path)));
        let entry = match mark {
            Some(e) if e.is_skip_worktree() => Some(e.clone()),
            _ => checkout_blob(repo, work, &path, side(entries.get(&path)), &eol_cfg)?,
        };
        let entry = entry.map(|mut entry| {
            entry.flags |= mark.map_or(0, |e| e.flags & CE_VALID);
            entry
        });
        put_entry(&mut entries, &path, entry);
    }
    let mut index = stashed.clone();
    index.entries = entries.into_values().collect();
    write_index(repo, &index)
}

fn by_path(index: &Index) -> Entries {
    let entries = index.entries.iter();
    entries.map(|e| (e.path.clone(), e.clone())).collect()
}

fn put_entry(entries: &mut Entries, path: &str, entry: Option<IndexEntry>) {
    match entry {
        Some(entry) => entries.insert(path.to_string(), entry),
        None => entries.remove(path),
    };
}

fn side(entry: Option<&IndexEntry>) -> Option<(Oid, u32)> {
    entry.map(|e| (e.oid, e.mode))
}
