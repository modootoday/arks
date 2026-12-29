//! Which work tree has a branch: in its `HEAD`, or in the middle of a rebase or bisect.
//!
//! Cite: <https://git-scm.com/docs/git-worktree>.

use super::{read_worktree_path, strip_verbatim};
use crate::error::CliResult;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::fs;
use std::path::{Path, PathBuf};

/// The path of another worktree that has branch `full_ref` checked out.
/// Git allows one checkout per branch (git-worktree(1)); a branch that is
/// being rebased or bisected counts as checked out, until `HEAD` there gets another branch.
/// A worktree whose `HEAD` cannot be read holds no branch.
pub(crate) fn branch_held_by_other_worktree(
    repo: &Repository,
    full_ref: &str,
) -> CliResult<Option<PathBuf>> {
    let here = repo.git_dir();
    let is_here = |dir: &Path| {
        dir == here || matches!((dir.canonicalize(), here.canonicalize()), (Ok(a), Ok(b)) if a == b)
    };
    worktree_where(repo, |dir| {
        !is_here(dir)
            && (Repository::open(dir)
                .and_then(|r| r.head_target())
                .is_ok_and(|t| matches!(t, RefTarget::Symbolic(name) if name == full_ref))
                || branch_left_for_a_while(dir, full_ref).is_some())
    })
}

/// The path of the worktree that has `full_ref` in `HEAD`, or rebases or bisects it, and whether
/// it bisects it. Measured: with several of them git names the last one.
pub(crate) fn branch_used_at(
    repo: &Repository,
    full_ref: &str,
) -> CliResult<Option<(PathBuf, bool)>> {
    for dir in work_tree_dirs(repo)?.iter().rev() {
        let what = branch_in_progress(dir, full_ref);
        let head = || Repository::open(dir).and_then(|repo| repo.head_target());
        if (what.is_some() || matches!(head(), Ok(RefTarget::Symbolic(name)) if name == full_ref))
            && let Ok(at) = work_tree_of(repo, dir)
        {
            return Ok(Some((at, what == Some("bisected"))));
        }
    }
    Ok(None)
}

/// The path of the first worktree with a Git directory that `holds` takes.
fn worktree_where(repo: &Repository, holds: impl Fn(&Path) -> bool) -> CliResult<Option<PathBuf>> {
    if !repo.common_dir().join("worktrees").is_dir() {
        return Ok(None);
    }
    for dir in work_tree_dirs(repo)? {
        if holds(&dir)
            && let Ok(path) = work_tree_of(repo, &dir)
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// [`git_dirs`] without that of a bare repository.
fn work_tree_dirs(repo: &Repository) -> CliResult<Vec<PathBuf>> {
    let common = repo.common_dir();
    let in_dot_git = common.file_name().is_some_and(|n| n == ".git");
    let bare = arks_config::ConfigSet::load(Some(common))
        .get_bool("core.bare")
        .unwrap_or(!in_dot_git);
    let dirs = git_dirs(repo)?.into_iter();
    Ok(dirs.filter(|dir| !bare || dir != common).collect())
}

/// The directories of `repo` that have a `HEAD`: the common one and that of each linked worktree.
pub(crate) fn git_dirs(repo: &Repository) -> CliResult<Vec<PathBuf>> {
    let common = repo.common_dir();
    let root = common.join("worktrees");
    let mut linked: Vec<PathBuf> = if root.is_dir() {
        fs::read_dir(&root)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect()
    } else {
        Vec::new()
    };
    linked.sort();
    linked.insert(0, common.to_path_buf());
    Ok(linked)
}

/// The worktree of `dir`, one of [`git_dirs`], as messages name it.
pub(crate) fn work_tree_of(repo: &Repository, dir: &Path) -> CliResult<PathBuf> {
    if dir != repo.common_dir() {
        return read_worktree_path(dir);
    }
    // Git names the Git directory when it is not `.git` (`--separate-git-dir`).
    let path = match dir.parent() {
        Some(top) if dir.file_name().is_some_and(|n| n == ".git") => top.to_path_buf(),
        _ => dir.to_path_buf(),
    };
    Ok(strip_verbatim(fs::canonicalize(&path).unwrap_or(path)))
}

/// The path of the worktree in which `full_ref` is being rebased or bisected, and which of the
/// two, but only where `HEAD` is still that of the rebase or the bisect. After a `checkout` of a
/// branch, and before a bisect has moved `HEAD`, it is not.
pub(crate) fn branch_left_for_a_while_at(
    repo: &Repository,
    full_ref: &str,
) -> CliResult<Option<(PathBuf, &'static str)>> {
    for dir in git_dirs(repo)? {
        if let Some(what) = branch_left_for_a_while(&dir, full_ref)
            && let Ok(at) = work_tree_of(repo, &dir)
        {
            return Ok(Some((at, what)));
        }
    }
    Ok(None)
}

fn branch_left_for_a_while(git_dir: &Path, full_ref: &str) -> Option<&'static str> {
    let what = branch_in_progress(git_dir, full_ref)?;
    let head = Repository::open(git_dir).and_then(|repo| repo.head_target());
    matches!(head, Ok(RefTarget::Direct(_))).then_some(what)
}

/// Whether a branch is being rebased or bisected in `git_dir`, and goes on from `full_ref` or
/// goes back to it at the end.
fn branch_in_progress(git_dir: &Path, full_ref: &str) -> Option<&'static str> {
    [
        ("rebase-merge/head-name", "rebased"),
        ("rebase-apply/head-name", "rebased"),
        ("BISECT_START", "bisected"),
        ("arks-bisect/start", "bisected"),
        ("arks/state/bisect/start", "bisected"),
    ]
    .into_iter()
    .find(|(file, _)| {
        fs::read_to_string(git_dir.join(file)).is_ok_and(|text| {
            let name = text.trim();
            name == full_ref || full_ref.strip_prefix("refs/heads/") == Some(name)
        })
    })
    .map(|(_, what)| what)
}
