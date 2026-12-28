//! What keeps `arks ws remove` without `--force` from deleting the directory of a workspace.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.3 item 3.

use crate::cmd::status_report::{Untracked, collect};
use crate::error::{CliError, CliResult};
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Refuse when `dir`, the directory of the workspace `ws_id` of `repo`, holds changes, or files
/// of which nobody can say whether they are changed.
pub(super) fn refuse(repo: &Repository, ws_id: &str, dir: &Path) -> CliResult<()> {
    // Nothing to lose when it is gone or empty.
    let is_empty = fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none());
    if is_empty || !dir.exists() {
        return Ok(());
    }
    let changed = changed_paths(repo, dir).map_err(|why| {
        CliError::Msg(format!(
            "cannot tell whether workspace `{ws_id}` contains modified or untracked files: {why}\n\
             use --keep-files to keep its directory or --force to delete it"
        ))
    })?;
    if changed.is_empty() {
        return Ok(());
    }
    let sample: Vec<String> = changed.into_iter().take(10).collect();
    Err(CliError::Msg(format!(
        "workspace `{ws_id}` contains modified or untracked files, use --force to delete it:\n  {}",
        sample.join("\n  ")
    )))
}

fn changed_paths(repo: &Repository, dir: &Path) -> CliResult<BTreeSet<String>> {
    // Without a `.git` of its own, a repository around the directory would answer for it.
    let git = dir.join(".git");
    if !git.exists() {
        let git = git.display();
        return Err(CliError::Msg(format!("'{git}' does not exist")));
    }
    let own = Repository::discover(dir)?;
    if fs::canonicalize(own.common_dir())? != fs::canonicalize(repo.common_dir())? {
        let git = git.display();
        return Err(CliError::Msg(format!("'{git}' is of another repository")));
    }
    let state = collect(&own, Untracked::Normal)?;
    let tracked = state.staged.keys().chain(state.unstaged.keys());
    let tracked = tracked.chain(state.unmerged.keys());
    Ok(tracked.chain(state.untracked.iter()).cloned().collect())
}
