//! What `stash` and `--autostash` say when they save nothing.

use super::{PushOpts, tree_of};
use crate::error::{CliError, CliResult};
use arks_index::IndexEntry;
use arks_oid::Oid;
use arks_repo::Repository;

/// The tree of the index, and the first file whose content the repository does not have.
pub(super) fn index_tree(
    repo: &mut Repository,
    entries: &[IndexEntry],
) -> CliResult<(Oid, Option<String>)> {
    if entries.is_empty() {
        return Ok((tree_of(repo, entries)?, None));
    }
    let (tree, _, missing) = crate::write_tree::write_tree_of_known_files(repo, entries)?;
    Ok((tree, missing))
}

/// An entry with a file that nobody can read would not come back: refuse it while the edits are
/// still in the work tree, in the words of git.
pub(super) fn no_index_tree(what: &str, o: &PushOpts) -> CliError {
    eprintln!("error: {what}");
    let text = if o.quiet { "" } else { NO_INDEX_TREE };
    CliError::Exit(if o.unnamed { 1 } else { 128 }, text.into())
}

pub(super) const NO_INDEX_TREE: &str = "Cannot save the current index state";

/// What `stash push` says when there is no new entry, as git does.
/// The entry was not stored; with `-q` git says nothing.
pub(super) fn not_saved(why: String, status: u8, quiet: bool) -> CliError {
    if quiet {
        return CliError::silent(status);
    }
    let mut text = "Cannot save the current status".to_string();
    if why.contains("File exists") {
        // The gate G17 looks for this mark.
        text.push_str("\n(STASH-001 — another process holds refs/stash.lock)");
    }
    CliError::Exit(status, text)
}
