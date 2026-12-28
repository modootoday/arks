//! The work tree that `lock`, `move`, `remove` and `unlock` are given, and what keeps it from
//! being moved or removed.
//!
//! Cite: <https://git-scm.com/docs/git-worktree> (`move`, `remove`, `<worktree>`). Where the page
//! is silent, runs of git 2.43.0 and 2.56.1 decide.

use super::{WorktreeInfo, absolutize, list_worktrees, strip_verbatim};
use crate::cmd::status_report::{Untracked, collect};
use crate::cmd::worktree_prune::shown;
use crate::error::{CliError, CliResult};
use crate::util::read_index;
use arks_index::{CE_VALID, IndexEntry};
use arks_repo::{Repository, read_git_file};
use std::collections::HashSet;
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

/// Refuse to `what` (`move` or `remove`) a locked work tree without a second `--force`.
pub(super) fn refuse_locked(target: &WorktreeInfo, what: &str, forces: usize) -> CliResult<()> {
    if !target.locked || forces > 1 {
        return Ok(());
    }
    let reason = target.lock_reason.as_deref().unwrap_or_default().trim_end();
    let why = match reason {
        "" => ";".to_string(),
        reason => format!(", lock reason: {reason}"),
    };
    Err(CliError::fatal(format!(
        "cannot {what} a locked working tree{why}\n\
         use '{what} -f -f' to override or unlock first"
    )))
}

/// Refuse to `what` (`move` or `remove`), also with `--force`, a directory that is not the work
/// tree of the record any more: its `.git` file has to lead there.
pub(super) fn refuse_unlinked(target: &WorktreeInfo, what: &str) -> CliResult<()> {
    let refused = |why: String| {
        CliError::fatal(format!(
            "validation failed, cannot {what} working tree: {why}"
        ))
    };
    let Some(admin) = &target.admin else {
        return Ok(());
    };
    let git_file = target.path.join(".git");
    let no_file = |code| {
        let git_file = git_file.display();
        refused(format!(
            "'{git_file}' is not a .git file, error code {code}"
        ))
    };
    if !git_file.exists() {
        let git_file = git_file.display();
        return Err(refused(format!("'{git_file}' does not exist")));
    }
    if git_file.is_dir() {
        return Err(no_file(10));
    }
    let text = fs::read(&git_file).unwrap_or_default();
    if !text.starts_with(b"gitdir: ") {
        return Err(no_file(5));
    }
    let named = read_git_file(&git_file).map_err(|_| no_file(7))?;
    if real(&named) != real(admin) {
        return Err(refused(format!(
            "'{}' does not point back to '{}'",
            target.path.display(),
            shown(&real(admin))
        )));
    }
    match Repository::open(admin).is_ok_and(|repo| repo.head_target().is_ok()) {
        true => Ok(()),
        false => Err(no_file(7)),
    }
}

/// Refuse to delete a work tree in which `status` finds something: a change that is staged or
/// not, a conflict, or an untracked file. `arg` is the name that the command was given.
pub(super) fn refuse_changed(target: &WorktreeInfo, arg: &str) -> CliResult<()> {
    let is_clean = match is_clean(&target.path) {
        Err(CliError::Msg(why)) => return Err(CliError::fatal(why)),
        answer => answer?,
    };
    match is_clean {
        true => Ok(()),
        false => Err(CliError::fatal(format!(
            "'{arg}' contains modified or untracked files, use --force to delete it"
        ))),
    }
}

fn is_clean(dir: &Path) -> CliResult<bool> {
    let repo = Repository::discover(dir)?;
    let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
    let key = "status.showuntrackedfiles";
    let hides_untracked =
        config.get(key).as_deref() == Some("no") || config.get_bool(key) == Some(false);
    let untracked = match hides_untracked {
        true => Untracked::No,
        false => Untracked::Normal,
    };
    let state = collect(&repo, untracked)?;
    // git does not look at a file that `update-index` marked, or that a sparse checkout leaves out.
    let index = read_index(&repo)?;
    let is_marked = |e: &&IndexEntry| e.flags & CE_VALID != 0 || e.is_skip_worktree();
    let marked = index.entries.iter().filter(is_marked);
    let marked: HashSet<&str> = marked.map(|e| e.path.as_str()).collect();
    let is_seen = |path: &String| !marked.contains(path.as_str());
    Ok(state.staged.is_empty()
        && !state.unstaged.keys().any(is_seen)
        && state.unmerged.is_empty()
        && state.untracked.is_empty())
}
