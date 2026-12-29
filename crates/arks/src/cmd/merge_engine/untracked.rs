//! Files that git does not track, in the way of a merge result.

use super::WorkOp;
use crate::cmd::in_the_way::InTheWay;
use crate::cmd::submodule_state::gitlink_paths;
use crate::error::{CliError, CliResult};
use arks_repo::Repository;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

/// On a file system that ignores case, `path` can name a tracked file whose
/// name differs in case only, in any part.
pub(crate) fn is_tracked_by_other_case(work: &Path, path: &str, known: &HashSet<&str>) -> bool {
    let mut others = known.iter().filter(|k| k.eq_ignore_ascii_case(path));
    others.any(|k| *k != path && is_same_place(work, k, path))
}

/// Do two names that differ in case only lead to the same file? Both are found
/// then, and where they differ the directory lists one name, which can have a
/// third spelling.
pub(crate) fn is_same_place(work: &Path, one: &str, other: &str) -> bool {
    let is_there = |path: &str| fs::symlink_metadata(work.join(path)).is_ok();
    if !is_there(one) || !is_there(other) {
        return false;
    }
    let mut dir = work.to_path_buf();
    one.split('/').zip(other.split('/')).all(|(a, b)| {
        let lists_one = a == b || {
            let names = fs::read_dir(&dir).into_iter().flatten().flatten();
            let is_name = |e: &fs::DirEntry| e.file_name().eq_ignore_ascii_case(a);
            names.filter(is_name).count() == 1
        };
        dir.push(a);
        lists_one
    })
}

/// What stands in the place of `path`: a file or link that a directory on the
/// way needs to replace, or the file at `path` itself. Nothing behind a link is
/// in the way.
pub(crate) fn in_the_place_of<'a>(work: &Path, path: &'a str) -> Option<&'a str> {
    let ends = path.match_indices('/').map(|(end, _)| end);
    for end in ends.chain([path.len()]) {
        let meta = fs::symlink_metadata(work.join(&path[..end])).ok()?;
        if !meta.is_dir() {
            return Some(&path[..end]);
        }
    }
    None
}

/// The files in the way of `paths` that are in no index entry, ignored or not.
fn in_the_way<'a>(
    repo: &Repository,
    work: &Path,
    paths: impl Iterator<Item = &'a str>,
    wanted_ignored: bool,
) -> CliResult<BTreeSet<&'a str>> {
    let index = crate::util::read_index(repo)?;
    let known: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let mut rules = None;
    let mut found = BTreeSet::new();
    for path in paths {
        let Some(path) = in_the_place_of(work, path) else {
            continue;
        };
        if known.contains(path) || is_tracked_by_other_case(work, path, &known) {
            continue;
        }
        let rules = rules.get_or_insert_with(|| crate::cmd::ignore::Ignore::new(work));
        let ignored = rules
            .matching_with_parents(path, false)
            .is_some_and(|m| m.excluded);
        if ignored == wanted_ignored {
            found.insert(path);
        }
    }
    Ok(found)
}

/// Those of `paths` where a file lies that is in no index entry. As in git, an
/// ignored file is no obstacle.
pub(crate) fn untracked_in_the_way<'a>(
    repo: &Repository,
    work: &Path,
    paths: impl Iterator<Item = &'a str>,
) -> CliResult<BTreeSet<&'a str>> {
    in_the_way(repo, work, paths, false)
}

/// The ignored files in the way of `paths`.
pub(crate) fn ignored_in_the_way<'a>(
    repo: &Repository,
    work: &Path,
    paths: impl Iterator<Item = &'a str>,
) -> CliResult<BTreeSet<&'a str>> {
    in_the_way(repo, work, paths, true)
}

/// The files that `ops` writes into the work tree. With `keep` our files are there already.
pub(super) fn files_written(ops: &[WorkOp], keep: bool) -> impl Iterator<Item = &str> {
    ops.iter().filter_map(move |op| match op {
        WorkOp::Remove(_) => None,
        WorkOp::Write { ours, .. } if keep && *ours => None,
        WorkOp::Write { side, .. } if side.mode == 0o160000 => None,
        WorkOp::Merged { path, .. }
        | WorkOp::ConflictText { path, .. }
        | WorkOp::Conflict { path, .. }
        | WorkOp::Write { path, .. } => Some(path.as_str()),
    })
}

/// The submodules that `ops` write.
fn gitlinks_written(ops: &[WorkOp], keep: bool) -> impl Iterator<Item = &str> {
    ops.iter().filter_map(move |op| match op {
        WorkOp::Write { path, side, ours } if side.mode == 0o160000 && !(keep && *ours) => {
            Some(path.as_str())
        }
        _ => None,
    })
}

/// Take the files and submodules out of `ops` that are new and outside of the sparse patterns:
/// they are not written, whatever stands there. A conflict is. Gives their names, and the texts
/// that a merge has made of them.
pub(super) fn leave_outside(
    repo: &Repository,
    work: &Path,
    ops: &mut Vec<WorkOp>,
    keep: bool,
) -> CliResult<(HashSet<String>, Vec<Vec<u8>>)> {
    if !crate::cmd::sparse_checkout::is_sparse(repo) {
        return Ok(Default::default());
    }
    let index = crate::util::read_index(repo)?;
    // A file that takes the place of a submodule is new there.
    let links: HashSet<&str> = gitlinks_written(ops, keep).collect();
    let known = index.entries.iter().map(|e| (e.path.as_str(), e.mode));
    let known = known.filter(|(path, mode)| *mode != 0o160000 || links.contains(path));
    let known: HashSet<&str> = known.map(|(path, _)| path).collect();
    let left = new_outside(repo, work, ops, keep, &known);
    let left: HashSet<String> = left.into_iter().map(str::to_owned).collect();
    let mut texts = Vec::new();
    for op in std::mem::take(ops) {
        match op {
            WorkOp::Merged { path, bytes, .. } if left.contains(&path) => texts.push(bytes),
            WorkOp::Write { path, .. } if left.contains(&path) => {}
            op => ops.push(op),
        }
    }
    Ok((left, texts))
}

/// The files and submodules that `ops` bring outside of the sparse patterns and that are not in
/// the index, which has the names `known`.
fn new_outside<'a>(
    repo: &Repository,
    work: &Path,
    ops: &'a [WorkOp],
    keep: bool,
    known: &HashSet<&str>,
) -> HashSet<&'a str> {
    let new = ops.iter().filter_map(|op| match op {
        WorkOp::Write { ours, .. } if keep && *ours => None,
        WorkOp::Merged { path, .. } | WorkOp::Write { path, .. } => Some(path.as_str()),
        _ => None,
    });
    let new = new.filter(|path| !known.contains(path));
    crate::cmd::marked::names_outside(repo, work, new)
}

/// Refuse, before anything is changed, to write over what the user has outside of the sparse
/// patterns, ignored or not: in the directory of a submodule that becomes a file, and in the
/// place of a new file.
pub(super) fn refuse_outside(
    repo: &Repository,
    work: &Path,
    ops: &[WorkOp],
    keep: bool,
) -> CliResult<()> {
    if !crate::cmd::sparse_checkout::is_sparse(repo) {
        return Ok(());
    }
    let index = crate::util::read_index(repo)?;
    let known: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let links = index.entries.iter().filter(|e| e.mode == 0o160000);
    let links: HashSet<&str> = links.map(|e| e.path.as_str()).collect();
    let files = files_written(ops, keep).filter(|path| links.contains(path));
    let mut new: Vec<&str> = crate::cmd::marked::names_outside(repo, work, files)
        .into_iter()
        .collect();
    new.extend(new_outside(repo, work, ops, keep, &known));
    new.sort_unstable();
    let known = |_: Option<&str>, path: &str| known.contains(path);
    let in_the_way = InTheWay::of(work, new.into_iter(), true, known);
    if in_the_way.is_empty() {
        return Ok(());
    }
    let text = in_the_way.text(&[], "merge", "merge");
    Err(CliError::Exit(1, format!("error: {text}")))
}

/// Refuse, before anything is changed, to write over such files.
/// Cite: <https://git-scm.com/docs/git-merge#_pre_merge_checks>
pub(super) fn refuse_untracked(
    repo: &Repository,
    work: &Path,
    ops: &[WorkOp],
    keep: bool,
) -> CliResult<()> {
    let written: Vec<&str> = files_written(ops, keep).collect();
    refuse_file_above(repo, work, ops, &written)?;
    let submodules = gitlink_paths(&crate::util::read_index(repo)?.entries);
    let new = gitlinks_written(ops, keep).filter(|path| !submodules.contains(*path));
    let files = untracked_in_the_way(repo, work, written.iter().copied().chain(new))?;
    // The directory of a submodule makes way for a file, whatever is in it.
    let mut written = written;
    written.retain(|path| !submodules.contains(*path));
    let mut in_the_way = directories_in_the_way(repo, work, ops, &written)?;
    in_the_way.files = files.into_iter().map(str::to_owned).collect();
    let text = if in_the_way.is_empty() {
        let is_dir = |p: &&str| fs::symlink_metadata(work.join(p)).is_ok_and(|m| m.is_dir());
        let dirs = written.iter().copied().filter(is_dir);
        match crate::cmd::start_directory::merge_refusal(work, dirs) {
            None => return Ok(()),
            Some(text) => text,
        }
    } else {
        in_the_way.text(&[], "merge", "merge")
    };
    Err(CliError::Exit(1, format!("error: {text}")))
}

/// Refuse where a file of the index stands in the place of a directory that is needed: it does
/// not give way, ignored or not.
fn refuse_file_above(
    repo: &Repository,
    work: &Path,
    ops: &[WorkOp],
    written: &[&str],
) -> CliResult<()> {
    let above = |path: &&str| {
        let place = in_the_place_of(work, path)?;
        (place.len() < path.len()).then(|| (path.to_string(), place.to_string()))
    };
    let above: Vec<(String, String)> = written.iter().filter_map(above).collect();
    if above.is_empty() {
        return Ok(());
    }
    let index = crate::util::read_index(repo)?;
    for (path, place) in above {
        let goes = |op: &WorkOp| matches!(op, WorkOp::Remove(path) if *path == place);
        if index.entries.iter().any(|e| e.path == place) && !ops.iter().any(goes) {
            return Err(CliError::Msg(format!(
                "{path}: non-directory component '{place}' in the way"
            )));
        }
    }
    Ok(())
}

/// The directories in the place of files to write that have untracked files in them.
fn directories_in_the_way(
    repo: &Repository,
    work: &Path,
    ops: &[WorkOp],
    written: &[&str],
) -> CliResult<InTheWay> {
    let is_dir = |p: &&str| fs::symlink_metadata(work.join(p)).is_ok_and(|m| m.is_dir());
    let mut dirs: Vec<&str> = written.iter().copied().filter(is_dir).collect();
    if dirs.is_empty() {
        return Ok(InTheWay::default());
    }
    dirs.sort_unstable();
    let index = crate::util::read_index(repo)?;
    let known: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let removed = ops.iter().filter_map(|op| match op {
        WorkOp::Remove(path) => Some(path.as_str()),
        _ => None,
    });
    let removed: HashSet<&str> = removed.collect();
    // One side has the file and the other one still has files in the directory.
    for dir in &dirs {
        let below = |p: &&str| p.strip_prefix(dir).is_some_and(|p| p.starts_with('/'));
        if known.iter().any(|p| below(p) && !removed.contains(p)) {
            return Err(CliError::Msg(format!("{dir}: directory in the way")));
        }
    }
    let known = |_: Option<&str>, path: &str| known.contains(path);
    Ok(InTheWay::of(work, dirs.into_iter(), false, known))
}

/// The refusal of a merge step in the words of the command: its exit status and
/// its last line.
pub(crate) fn refused_as(e: CliError, code: u8, last: &str) -> CliError {
    match e {
        CliError::Exit(1, text) => CliError::Exit(code, format!("{text}\n{last}")),
        other => other,
    }
}
