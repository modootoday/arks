//! The index entry of a file in the work tree. It has the size and the times of the file only when
//! the file holds the blob of the entry, or a later command takes the file as unchanged.
//!
//! Cite: git-update-index(1), "Using --refresh",
//! <https://git-scm.com/docs/git-update-index#_using_refresh>.

use crate::cmd::stash::holds_another_blob;
use crate::cmd::working_tree::stat_entry;
use crate::error::CliResult;
use arks_index::IndexEntry;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// The entry of a file that is not looked at. The next command reads the file.
pub(crate) fn entry_without_times(path: &str, oid: Oid, mode: u32, size: u32) -> IndexEntry {
    IndexEntry {
        ctime_sec: 0,
        ctime_nsec: 0,
        mtime_sec: 0,
        mtime_nsec: 0,
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        size,
        oid,
        flags: path.len().min(0x0fff) as u16,
        flags_extended: None,
        path: path.to_owned(),
    }
}

/// The entry of the file that was just written for the blob `oid`. It is made before the next
/// file is written: a later edit has other times then.
pub(crate) fn entry_of_written(
    work: &Path,
    path: &str,
    oid: Oid,
    mode: u32,
) -> CliResult<IndexEntry> {
    let meta = fs::symlink_metadata(work.join(path))?;
    let mut entry = stat_entry(path, oid, &meta);
    entry.mode = mode;
    Ok(entry)
}

/// The entry of a file that may hold something else than the blob `oid`. The times are read
/// first, before `is_other` reads the file: an edit in between has other ones.
pub(crate) fn entry_of_file(
    work: &Path,
    path: &str,
    (oid, mode): (Oid, u32),
    is_other: impl FnOnce() -> CliResult<bool>,
) -> CliResult<IndexEntry> {
    match entry_of_written(work, path, oid, mode) {
        Ok(entry) if !is_other()? => Ok(entry),
        _ => Ok(entry_without_times(path, oid, mode, 0)),
    }
}

/// The entry of `.gitmodules` for the blob `oid` that was made from it.
pub(crate) fn entry_of_gitmodules(
    repo: &Repository,
    work: &Path,
    oid: Oid,
) -> CliResult<IndexEntry> {
    let (path, blob) = (".gitmodules", (oid, 0o100644));
    entry_of_file(work, path, blob, || {
        holds_another_blob(repo, work, path, blob)
    })
}

/// Give the entries of the files `written` their size and times. An entry that names another
/// blob or mode than the one that was written gets none. Returns whether there were any.
pub(crate) fn record_written(entries: &mut [IndexEntry], written: Vec<IndexEntry>) -> bool {
    let written = written.into_iter().map(|e| (e.path.clone(), e));
    let mut written: HashMap<String, IndexEntry> = written.collect();
    let mut any = false;
    for e in entries.iter_mut().filter(|e| e.stage() == 0) {
        let Some(file) = written.remove(&e.path) else {
            continue;
        };
        let fresh = if (file.oid, file.mode) != (e.oid, e.mode) {
            entry_without_times(&e.path, e.oid, e.mode, 0)
        } else if e.mode & 0o170000 == 0o100000 {
            file
        } else {
            continue;
        };
        *e = IndexEntry {
            flags: e.flags,
            flags_extended: e.flags_extended,
            ..fresh
        };
        any = true;
    }
    any
}
