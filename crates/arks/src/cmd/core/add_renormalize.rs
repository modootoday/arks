//! What `add --renormalize` stages of the tracked files.

use crate::cmd::mail::plain_io;
use crate::cmd::submodule_state::open_submodule_repo;
use crate::error::{CliError, CliResult};
use arks_index::{Index, IndexEntry};
use std::fs;
use std::path::Path;

/// Takes out of `tracked` what is not staged as a file: submodules and files that a sparse
/// checkout leaves out stay as they are, and a path that is a repository now goes into
/// `commits`. Another directory makes the inner error, with which the command ends after it
/// has staged the rest.
///
/// Primary: <https://git-scm.com/docs/git-add> (`--renormalize`).
pub(super) fn take_out(
    work: &Path,
    index: &Index,
    tracked: &mut Vec<usize>,
    commits: &mut Vec<IndexEntry>,
) -> CliResult<CliResult<()>> {
    let mut unable = Vec::new();
    for idx in std::mem::take(tracked) {
        let entry = &index.entries[idx];
        let path = &entry.path;
        let file = work.join(path);
        let meta = match fs::symlink_metadata(&file) {
            _ if entry.mode == 0o160000 => continue,
            Ok(meta) => meta,
            Err(_) if entry.is_skip_worktree() => continue,
            Err(e) => {
                let why = plain_io(&e);
                return Err(CliError::fatal(format!("unable to stat '{path}': {why}")));
            }
        };
        if !meta.is_dir() {
            tracked.push(idx);
            continue;
        }
        let commit = open_submodule_repo(&file).and_then(|repo| repo.head_oid().ok());
        if let Some(commit) = commit {
            let mut entry = crate::cmd::working_tree::stat_entry(path, commit, &meta);
            entry.mode = 0o160000;
            commits.push(entry);
        } else {
            unable.push(format!(
                "error: '{path}' does not have a commit checked out\n\
                 error: unable to index file '{path}'"
            ));
        }
    }
    Ok(match unable.is_empty() {
        true => Ok(()),
        false => Err(CliError::Exit(255, unable.join("\n"))),
    })
}
