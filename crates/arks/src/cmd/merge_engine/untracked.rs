//! Files that git does not track, in the way of a merge result.

use crate::error::CliResult;
use arks_repo::Repository;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

/// On a file system that ignores case, `path` can name a tracked file whose
/// name differs in case only, in any part; some directory on the way then does
/// not list the part as it is written here.
fn is_tracked_by_other_case(work: &Path, path: &str, known: &HashSet<&str>) -> bool {
    let mut dir = work.to_path_buf();
    let as_written = path.split('/').all(|part| {
        let listed = fs::read_dir(&dir).is_ok_and(|mut entries| {
            entries.any(|e| e.is_ok_and(|e| e.file_name().to_string_lossy() == part))
        });
        dir.push(part);
        listed
    });
    !as_written && known.iter().any(|k| k.eq_ignore_ascii_case(path))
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

/// git's text for `merge` and `reset`.
pub(crate) fn would_be_overwritten(paths: &BTreeSet<&str>, by: &str) -> String {
    let list: String = paths.iter().map(|p| format!("\t{p}\n")).collect();
    format!(
        "error: The following untracked working tree files would be overwritten by {by}:\n{list}Please move or remove them before you {by}.\nAborting"
    )
}
