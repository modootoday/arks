//! `--index`: a file that the patch changes has to be as the index has it.
//!
//! Primary: <https://git-scm.com/docs/git-apply> (`--index`).

use crate::cmd::attr::{has_encoding, has_filter};
use crate::cmd::converted;
use crate::cmd::file_record::FileRecords;
use crate::error::CliResult;
use arks_index::Index;
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// The content of the file `path`, or the line that says why there is none for the patch.
pub(super) fn content(
    repo: &Repository,
    work: &Path,
    records: FileRecords,
    index: &Index,
    path: &str,
) -> CliResult<Result<Vec<u8>, String>> {
    let error = |what: &str| format!("error: {path}: {what}");
    let entry = index.entries.iter().find(|e| e.path == path);
    let entry = entry.filter(|e| e.stage() == 0);
    let is_restored = match entry {
        // A checkout does not write other encodings yet.
        Some(entry)
            if entry.mode != 0o120_000
                && is_missing(work, path, entry.mode)
                && has_encoding(repo, work, path) =>
        {
            return Ok(Err(error("does not match index")));
        }
        Some(entry) => restore_missing(repo, work, path, (entry.oid, entry.mode))?,
        None => false,
    };
    if fs::read(work.join(path)).is_err() {
        return Ok(Err(error("No such file or directory")));
    }
    let Some(entry) = entry else {
        return Ok(Err(error("does not exist in index")));
    };
    // The record of a file that was just written is older than the file.
    if !is_restored && !converted::is_as_recorded(repo, work, records, entry)? {
        return Ok(Err(error("does not match index")));
    }
    // A checkout does not write other encodings yet: such a file would come back in UTF-8.
    if entry.mode != 0o120_000 && has_filter(repo, work, path) {
        let content = converted::read(repo, work, path, Some(&entry.oid), false);
        let content = RawObject::new(ObjectKind::Blob, content.unwrap_or_default());
        if content.oid(repo.object_format())? != entry.oid {
            return Ok(Err(error("does not match index")));
        }
    }
    // The index knows this file: what it holds counts, as in git.
    Ok(Ok(repo.get_object(&entry.oid)?.payload))
}

/// A file that `--index` finds in the index and not in the work tree is checked out before the
/// patch is looked at. It stays there with `--check` and after a refusal too (measured with git
/// 2.43.0 and 2.56.1). Tells whether it was.
fn restore_missing(
    repo: &Repository,
    work: &Path,
    path: &str,
    (oid, mode): (Oid, u32),
) -> CliResult<bool> {
    if !is_missing(work, path, mode) {
        return Ok(false);
    }
    let file = crate::cmd::switch_tree::TreeFile { oid, mode };
    crate::cmd::replay_undo::write_file(repo, work, path, &file)?;
    Ok(true)
}

fn is_missing(work: &Path, path: &str, mode: u32) -> bool {
    let file = fs::symlink_metadata(work.join(path));
    mode != 0o160000 && file.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}
