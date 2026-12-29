//! Whether a checkout can leave a file as it is.

use super::{CheckoutPolicy, join_rel};
use arks_index::IndexEntry;
use arks_repo::Repository;
use std::borrow::Cow;
use std::fs;
use std::path::Path;

/// Whether the file at `path` is the unchanged one of `e`. One from the second in which the index
/// was written can have an edit that does not show: it is written again.
/// Cite: <https://git-scm.com/docs/racy-git>
pub(super) fn holds_entry(
    e: &IndexEntry,
    path: &Path,
    policy: &CheckoutPolicy,
    index_seconds: u32,
) -> bool {
    let Ok(file) = fs::symlink_metadata(path) else {
        return false;
    };
    let kind = file.file_type();
    let is_kind = if e.mode == 0o120000 && policy.symlinks {
        kind.is_symlink()
    } else {
        kind.is_file()
    };
    is_kind
        && policy.has_mode_of(e, &file)
        && e.mtime_sec < index_seconds
        && policy.records.fit(e, &file)
}

/// Whether the file of a kept entry is what a checkout would write for it. One as young as the
/// index file can have an edit that does not show in its size and times.
/// Cite: <https://git-scm.com/docs/racy-git>
pub(super) fn is_as_written(
    repo: &Repository,
    work: &Path,
    policy: &CheckoutPolicy,
    e: &IndexEntry,
) -> bool {
    let (Ok(path), Ok(blob)) = (join_rel(work, &e.path), repo.store().get_shared(&e.oid)) else {
        return false;
    };
    let is_link = fs::symlink_metadata(&path).is_ok_and(|file| file.file_type().is_symlink());
    if is_link {
        let target = String::from_utf8_lossy(&blob.payload);
        return fs::read_link(&path).is_ok_and(|link| link == Path::new(target.as_ref()));
    }
    let content = match e.mode {
        0o120_000 => Cow::Borrowed(&blob.payload[..]),
        _ => policy.normalize_checkout(work, &e.path, &blob.payload),
    };
    fs::read(&path).is_ok_and(|file| file == *content)
}
