//! The untracked files of `git stash push -u` and `-a`.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`--include-untracked`, `--all`).

use super::{PushOpts, Selected, Untracked, remove_empty_parents};
use crate::error::CliResult;
use crate::util::read_index;
use arks_index::IndexEntry;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// The files that go into the stash. An untracked repository stays where it is, with all its
/// files, and is named; it is still a reason to make a stash. The second value says whether
/// there is such a reason.
pub(super) fn to_save(
    work: &Path,
    entries: &[IndexEntry],
    which: Untracked,
    selected: &mut Selected<'_>,
) -> CliResult<(Vec<String>, bool)> {
    let mut paths = Vec::new();
    if which != Untracked::None {
        let ignore_rules = which == Untracked::NotIgnored;
        crate::cmd::shared::collect_untracked_sorted(
            work,
            work,
            entries,
            &mut paths,
            ignore_rules,
        )?;
    }
    paths.retain(|p| selected.untracked(p));
    let any = !paths.is_empty();
    let (repositories, files): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| p.ends_with('/'));
    for path in repositories {
        eprintln!("Ignoring path {path}");
    }
    Ok((files, any))
}

/// Remove the files that are in the stash now, and the directories that are empty then.
pub(super) fn remove_saved(
    repo: &Repository,
    work: &Path,
    o: &PushOpts,
    files: &[String],
) -> CliResult<()> {
    for path in files {
        let abs = work.join(path);
        let _ = fs::remove_file(&abs);
        remove_empty_parents(work, &abs);
    }
    if o.untracked != Untracked::None && o.pathspecs.is_empty() {
        let all = o.untracked == Untracked::All;
        let index = read_index(repo)?;
        crate::cmd::clean::remove_empty_directories(work, &index.entries, all);
    }
    Ok(())
}
