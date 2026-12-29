//! Files with converted line ends or `ident` keywords, for the commands that work with patches: a
//! patch has the lines as the index has them, the work tree has them as a checkout writes them.
//!
//! Primary: <https://git-scm.com/docs/gitattributes> (`text`, `eol`, `ident`),
//! <https://git-scm.com/docs/git-config> (`core.autocrlf`, `core.eol`).

use super::attr::EolConfig;
use super::file_record::FileRecords;
use crate::error::CliResult;
use arks_index::IndexEntry;
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// `raw` from the file `path` as the index would have it. `entry` is what it has now.
pub(crate) fn stored(
    repo: &Repository,
    work: &Path,
    path: &str,
    entry: Option<&Oid>,
    raw: &[u8],
) -> Vec<u8> {
    EolConfig::load(repo.git_dir())
        .normalize_checkin_for_entry(repo, work, path, entry, raw)
        .into_owned()
}

/// `content` as a checkout writes it to the file `path` with `mode`.
pub(crate) fn for_file(
    repo: &Repository,
    work: &Path,
    path: &str,
    mode: u32,
    content: &[u8],
) -> Vec<u8> {
    if mode == 0o120000 {
        return content.to_vec();
    }
    EolConfig::load(repo.git_dir())
        .normalize_checkout(work, repo.git_dir(), path, content)
        .into_owned()
}

/// The file `path` as `apply` compares it with a patch, `None` without one. With `is_raw`, for a
/// patch that has CRLF itself, and for a link nothing is converted.
pub(crate) fn read(
    repo: &Repository,
    work: &Path,
    path: &str,
    entry: Option<&Oid>,
    is_raw: bool,
) -> Option<Vec<u8>> {
    let raw = fs::read(work.join(path)).ok()?;
    Some(match is_raw || work.join(path).is_symlink() {
        true => raw,
        false => stored(repo, work, path, entry, &raw),
    })
}

/// Whether the file of `entry` is the one that the index recorded. Another time is another file
/// here, also when the content is the same, and an entry without times has no file that is known:
/// `read-tree HEAD` leaves such entries. The content decides for a file from the second in which
/// the index was written, and for an entry without a size.
pub(crate) fn is_as_recorded(
    repo: &Repository,
    work: &Path,
    records: FileRecords,
    entry: &IndexEntry,
) -> CliResult<bool> {
    let file = work.join(&entry.path);
    let Ok(meta) = fs::symlink_metadata(&file) else {
        return Ok(false);
    };
    if (entry.mtime_sec, entry.ctime_sec) == (0, 0) {
        return Ok(false);
    }
    let is_marked = entry.size == 0 && meta.len() != 0;
    if meta.file_type().is_symlink() {
        let content = RawObject::new(ObjectKind::Blob, fs::read(&file)?);
        return Ok(content.oid(repo.object_format())? == entry.oid);
    }
    if !is_marked && !records.fit(entry, &meta) {
        return Ok(false);
    }
    if !is_marked && records.is_older(entry) {
        return Ok(true);
    }
    let content = stored(repo, work, &entry.path, Some(&entry.oid), &fs::read(&file)?);
    Ok(RawObject::new(ObjectKind::Blob, content).oid(repo.object_format())? == entry.oid)
}
