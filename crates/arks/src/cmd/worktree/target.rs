//! The work tree that `lock`, `move`, `remove` and `unlock` are given.
//!
//! Cite: <https://git-scm.com/docs/git-worktree> (`move`, `remove`, `<worktree>`). Where the page
//! is silent, runs of git 2.43.0 and 2.56.1 decide.

use super::{WorktreeInfo, absolutize, list_worktrees, strip_verbatim};
use crate::error::{CliError, CliResult};
use arks_repo::Repository;
use std::fs;
use std::path::{Path, PathBuf};

/// The work tree that `arg` names: by the last parts of its path when no other one ends in them,
/// else by its path from the current directory. The name of its record does not count.
pub(super) fn find(repo: &Repository, arg: &str) -> CliResult<WorktreeInfo> {
    let no_work_tree = || CliError::fatal(format!("'{arg}' is not a working tree"));
    if arg.is_empty() {
        return Err(no_work_tree());
    }
    let mut trees = list_worktrees(repo)?;
    let end = format!("/{}", slashes(arg));
    let is_end = |tree: &WorktreeInfo| slashes(&tree.path.to_string_lossy()).ends_with(&end);
    let mut ends_in = (0..trees.len()).filter(|i| is_end(&trees[*i]));
    let by_end = match (ends_in.next(), ends_in.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    };
    let wanted = real(&absolutize(Path::new(arg))?);
    let found = by_end.or_else(|| trees.iter().position(|tree| real(&tree.path) == wanted));
    found.map(|i| trees.swap_remove(i)).ok_or_else(no_work_tree)
}

fn slashes(path: &str) -> String {
    match cfg!(windows) {
        true => path.replace('\\', "/"),
        false => path.to_string(),
    }
}

/// `path` without links and `..`. When it is gone, that is said of the directory it was in.
pub(super) fn real(path: &Path) -> PathBuf {
    let whole = fs::canonicalize(path).or_else(|gone| match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => fs::canonicalize(parent).map(|dir| dir.join(name)),
        _ => Err(gone),
    });
    strip_verbatim(whole.unwrap_or_else(|_| path.to_path_buf()))
}
