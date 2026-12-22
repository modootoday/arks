//! Files that git does not track, in the way of a merge result.

use super::WorkOp;
use crate::error::{CliError, CliResult};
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
fn in_the_place_of<'a>(work: &Path, path: &'a str) -> Option<&'a str> {
    let ends = path.match_indices('/').map(|(end, _)| end);
    for end in ends.chain([path.len()]) {
        let meta = fs::symlink_metadata(work.join(&path[..end])).ok()?;
        if !meta.is_dir() {
            return Some(&path[..end]);
        }
    }
    None
}

/// Refuse, before anything is changed, to write over files that are in no
/// index entry. As in git, an ignored file is no obstacle.
/// Cite: <https://git-scm.com/docs/git-merge#_pre_merge_checks>
pub(super) fn refuse_untracked(
    repo: &Repository,
    work: &Path,
    ops: &[WorkOp],
    keep: bool,
) -> CliResult<()> {
    let index = crate::util::read_index(repo)?;
    let known: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let mut ignored = None;
    let mut in_the_way = BTreeSet::new();
    for op in ops {
        let path = match op {
            WorkOp::Remove(_) => continue,
            WorkOp::Write { ours, .. } if keep && *ours => continue,
            WorkOp::Write { side, .. } if side.mode == 0o160000 => continue,
            WorkOp::Merged { path, .. }
            | WorkOp::ConflictText { path, .. }
            | WorkOp::Conflict { path, .. }
            | WorkOp::Write { path, .. } => path.as_str(),
        };
        let Some(path) = in_the_place_of(work, path) else {
            continue;
        };
        if known.contains(path) || is_tracked_by_other_case(work, path, &known) {
            continue;
        }
        let rules = ignored.get_or_insert_with(|| crate::cmd::ignore::Ignore::new(work));
        if !rules
            .matching_with_parents(path, false)
            .is_some_and(|m| m.excluded)
        {
            in_the_way.insert(path);
        }
    }
    if in_the_way.is_empty() {
        return Ok(());
    }
    let list: String = in_the_way.iter().map(|p| format!("\t{p}\n")).collect();
    Err(CliError::Exit(
        1,
        format!(
            "error: The following untracked working tree files would be overwritten by merge:\n{list}Please move or remove them before you merge.\nAborting"
        ),
    ))
}
