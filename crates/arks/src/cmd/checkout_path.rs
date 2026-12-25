//! The path that names a work tree in a refusal.

use crate::error::CliResult;
use arks_repo::Repository;

/// The path stock git names for the worktree that has a branch checked out: a linked
/// worktree's own path; for the main worktree the real path of the common git directory without
/// a trailing `/.git`, which for a git directory not named `.git` is that directory itself.
pub(crate) fn checkout_path(repo: &Repository) -> CliResult<String> {
    let common = std::fs::canonicalize(repo.common_dir())?;
    let git_dir = std::fs::canonicalize(repo.git_dir())?;
    let path = if git_dir != common {
        crate::util::work_tree(repo)?
    } else if common.file_name().is_some_and(|name| name == ".git") {
        common.parent().map(|p| p.to_path_buf()).unwrap_or(common)
    } else {
        common
    };
    let path = path.display().to_string();
    Ok(crate::cmd::shared::normalize_windows_symlink_target(&path))
}
