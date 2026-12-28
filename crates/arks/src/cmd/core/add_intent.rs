//! `git add -N`: the entries of files that have no content in the index yet.
//!
//! Primary: <https://git-scm.com/docs/git-add> (`--intent-to-add`).

use super::add::INTENT_TO_ADD;
use crate::cmd::entry_mode::mode_before;
use crate::cmd::shared::{TrustedModes, effective_file_mode};
use crate::error::CliResult;
use arks_index::IndexEntry;
use arks_object::{ObjectKind, RawObject, write_loose};
use arks_repo::Repository;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Put an entry for each of `paths` into `updates`: the empty blob, flagged intent-to-add
/// (index v3 extended flag). The blob is written too, since a `diff` may read it. `index` has the
/// entries that are there.
pub(super) fn stage(
    repo: &Repository,
    work: &Path,
    index: &[IndexEntry],
    paths: Vec<String>,
    updates: &mut HashMap<String, IndexEntry>,
) -> CliResult<()> {
    if paths.is_empty() && updates.is_empty() {
        return Ok(());
    }
    let empty = RawObject::new(ObjectKind::Blob, Vec::new());
    let oid = write_loose(repo.store().objects_dir(), repo.object_format(), &empty)?;
    for path in paths {
        let meta = fs::symlink_metadata(work.join(&path))?;
        let mut entry = crate::cmd::working_tree::stat_entry(&path, oid, &meta);
        if meta.is_file() {
            entry.mode = effective_file_mode(
                &meta,
                mode_before(index, &path),
                TrustedModes::of(repo),
                None,
            );
        }
        entry.size = 0;
        entry.flags |= arks_index::CE_EXTENDED;
        entry.flags_extended = Some(INTENT_TO_ADD);
        updates.insert(path, entry);
    }
    Ok(())
}
