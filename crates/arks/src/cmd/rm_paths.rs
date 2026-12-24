//! Which paths `rm` removes.

use super::pathspec::{Everything, Found, Kind};
use super::pathspec_args;
use crate::error::{CliError, CliResult};
use arks_index::Index;
use arks_repo::Repository;
use std::path::Path;

/// The paths of the index that the arguments of `rm` select (git-rm(1)): each argument
/// has to select something, and `-r` is needed for one that names a directory.
pub(super) fn selected(
    repo: &Repository,
    work: &Path,
    index: &Index,
    args: &[String],
    recursive: bool,
    ignore_unmatch: bool,
) -> CliResult<Vec<String>> {
    let spec = pathspec_args::read(work, args, Everything::Directory)?;
    let attributes = pathspec_args::attributes(repo, work, index);
    let mut selection = spec.selection();
    let mut paths: Vec<(&str, Kind)> = index
        .entries
        .iter()
        .map(|e| {
            let submodule = e.mode == 0o160000;
            let kind = if submodule {
                Kind::Submodule
            } else {
                Kind::File
            };
            (e.path.as_str(), kind)
        })
        .collect();
    // A path with a conflict has more than one entry.
    paths.dedup_by_key(|(path, _)| *path);
    let targets = paths
        .into_iter()
        .filter(|(path, kind)| selection.take(path, *kind, &attributes))
        .map(|(path, _)| path.to_string())
        .collect();
    for (arg, found) in selection.outcomes() {
        match found {
            None if !ignore_unmatch => {
                return Err(CliError::fatal(format!(
                    "pathspec '{arg}' did not match any files"
                )));
            }
            Some(Found::Below) if !recursive => {
                return Err(CliError::fatal(format!(
                    "not removing '{arg}' recursively without -r"
                )));
            }
            _ => {}
        }
    }
    Ok(targets)
}
