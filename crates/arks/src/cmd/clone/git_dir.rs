//! The place that `--separate-git-dir` names.

use crate::error::{CliError, CliResult};
use std::fs;
use std::path::Path;

/// Refuse a place that is there already, or whose parent is not. The target is made first, with
/// the directories above it: the place may lie in it, and is taken when it lies above it.
pub(super) fn refuse_taken(git_dir: Option<&Path>, cwd: &Path, dest: &Path) -> CliResult<()> {
    let Some(dir) = git_dir else {
        return Ok(());
    };
    if dir.as_os_str().is_empty() {
        return Err(CliError::fatal("The empty string is not a valid path"));
    }
    // Windows takes `x/..` out of a path without a look at `x`; elsewhere `..` stays.
    let whole = std::path::absolute(cwd.join(dir))?;
    let target = std::path::absolute(cwd.join(dest))?;
    let empty = fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none());
    if empty || (target.starts_with(&whole) && !dir.exists()) {
        return Err(CliError::fatal(format!("{} already exists", dir.display())));
    }
    if fs::symlink_metadata(dir).is_ok() {
        return Err(CliError::fatal(format!(
            "repository path '{}' already exists and is not an empty directory.",
            dir.display()
        )));
    }
    let above: Vec<&Path> = whole.ancestors().skip(1).collect();
    let refuse = |path: &Path, why: &str| {
        let path = path.display();
        Err(CliError::fatal(format!("Invalid path '{path}': {why}")))
    };
    // Above `..` is a directory that was looked at before.
    let there = |d: &Path| d.is_dir() || target.starts_with(d) || d.ends_with("..");
    match above.iter().rev().find(|d| !there(d)) {
        Some(file) if file.exists() => refuse(&whole, "Not a directory"),
        Some(missing) => refuse(missing, "No such file or directory"),
        None => Ok(()),
    }
}
