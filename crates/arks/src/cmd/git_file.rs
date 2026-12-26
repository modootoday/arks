//! The `.git` file of a work tree whose git directory is elsewhere.
//!
//! Primary: <https://git-scm.com/docs/gitrepository-layout>, "gitdir: <path>".

use super::pathspec_args::shown;
use std::path::Path;

/// Name the git directory `git_dir` in the `.git` file of `work_tree`, by its path as git writes
/// it. Git for Windows refuses the form `\\?\C:\r` there.
pub(crate) fn write(work_tree: &Path, git_dir: &Path) -> std::io::Result<()> {
    let text = format!("gitdir: {}\n", shown(git_dir));
    std::fs::write(work_tree.join(".git"), text)
}
