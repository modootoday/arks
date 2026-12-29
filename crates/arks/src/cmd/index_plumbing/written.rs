//! The index that `update-index` and `read-tree` write.

use crate::error::CliResult;
use crate::util::{index_form, index_form_of, new_index_form, write_index, write_index_in};
use arks_index::{Index, IndexEntry};
use arks_repo::Repository;
use std::fs;

/// Write the index of `update-index`; `version` is the one of `--index-version`.
pub(super) fn write_update_index(
    repo: &Repository,
    index: &Index,
    version: Option<u32>,
) -> CliResult<()> {
    match version {
        Some(version) => write_index_in(repo, index, index_form_of(repo, version)?),
        None => write_index(repo, index),
    }
}

/// Write what `read-tree` has read, into the file `to` or the index.
pub(super) fn write_read_tree(
    repo: &Repository,
    merging: bool,
    version: u32,
    entries: Vec<IndexEntry>,
    to: Option<String>,
) -> CliResult<()> {
    let form = match merging {
        true => index_form(repo)?,
        false => new_index_form(repo)?,
    };
    let new_index = Index {
        version,
        entries,
        extensions: Vec::new(),
    };
    match to {
        Some(path) => {
            let bytes = new_index.write_in(form, repo.oid_kind(), None)?;
            fs::write(path, bytes)?;
        }
        None => write_index_in(repo, &new_index, form)?,
    }
    Ok(())
}
