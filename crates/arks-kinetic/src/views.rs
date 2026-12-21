//! Materialized-view layout names under `$GIT_COMMON_DIR/arks/views/`.
//!
//! Only the names other commands need before the `view` verbs exist: what
//! `arks lock` skips and what `kinetic disable --purge` refuses over.
//! ADR: `.spec/adr/20261221071212-materialized-views-an-arks-owned-snapshot-directory-for.adr.md`
//! (Decision 3, blob cache; Decision 10 prerequisite (4); Decision 12, ids and lock names).

use crate::error::KineticError;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Directory under `$GIT_COMMON_DIR/arks/` that holds every view and its stores.
pub const VIEWS_DIR_NAME: &str = "views";
/// Blob cache directory under `arks/views/` (Decision 3).
pub const VIEW_BLOBS_DIR_NAME: &str = ".blobs";
/// Named stores directory under `arks/views/` (Decision 5).
pub const VIEW_STORE_DIR_NAME: &str = ".store";
/// Frozen shared sets directory under `arks/views/` (Decision 5).
pub const VIEW_SHARED_DIR_NAME: &str = ".shared";
/// The directories under `arks/views/` that are not view records.
pub const VIEW_NON_RECORD_DIR_NAMES: [&str; 3] = [
    VIEW_BLOBS_DIR_NAME,
    VIEW_STORE_DIR_NAME,
    VIEW_SHARED_DIR_NAME,
];
/// A view's record file inside `arks/views/<id>/`.
pub const VIEW_RECORD_FILE_NAME: &str = "view.json";
/// Lock-file slug prefix of a view lock (`view-<id>.lock` / `.meta`, Decision 12).
pub const VIEW_LOCK_SLUG_PREFIX: &str = "view-";
/// Length of a view id: 12 hex digits of milliseconds plus 16 random hex digits.
pub const VIEW_ID_LEN: usize = 28;

/// `$GIT_COMMON_DIR/arks/views/`.
pub fn views_root(common_dir: &Path) -> PathBuf {
    common_dir.join("arks").join(VIEWS_DIR_NAME)
}

/// `$GIT_COMMON_DIR/arks/views/.blobs/`.
pub fn view_blobs_dir(common_dir: &Path) -> PathBuf {
    views_root(common_dir).join(VIEW_BLOBS_DIR_NAME)
}

/// `true` for a well-formed view id: exactly 28 lowercase hex digits.
pub fn is_view_id(name: &str) -> bool {
    name.len() == VIEW_ID_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `true` when `dir` is a view record: its name is a view id and it holds
/// `view.json`. `.blobs`, `.store` and `.shared` are never records.
pub fn is_view_record_dir(dir: &Path) -> bool {
    dir.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_view_id)
        && dir.join(VIEW_RECORD_FILE_NAME).is_file()
}

/// View record directories under `arks/views/`, sorted. A missing
/// `arks/views/` is an empty list.
pub fn list_view_record_dirs(common_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let root = views_root(common_dir);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() && is_view_record_dir(&entry.path()) {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

/// Id-named directories under `arks/views/` that hold no record: a view whose
/// `view create` has not written its record yet, or one left over. Sorted; a
/// missing `arks/views/` is an empty list.
pub fn list_view_dirs_without_record(common_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let root = views_root(common_dir);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let id_named = entry.file_name().to_str().is_some_and(is_view_id);
        if id_named && entry.file_type()?.is_dir() && !is_view_record_dir(&path) {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// `view-*.lock` files in the lanes lock directory, sorted. A view lock is held
/// by `view create` before its record exists and by `view discard` after the
/// record is gone (Decision 12). A missing directory is an empty list.
pub fn list_view_lock_files(common_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let dir = crate::lanes::lane_locks_dir(common_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(VIEW_LOCK_SLUG_PREFIX)
            && name.ends_with(".lock")
            && !entry.file_type()?.is_dir()
        {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

/// The id a view lock file names: `view-<id>.lock` gives `<id>`.
fn view_lock_id(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.strip_prefix(VIEW_LOCK_SLUG_PREFIX)
        .and_then(|n| n.strip_suffix(".lock"))
        .unwrap_or(&name)
        .to_string()
}

fn dir_id(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// What a refusal over a view path tells the user to do, for the arks of today.
///
/// This arks has no `arks view` command yet, so no view can be running from it,
/// and `lock clear` refuses these paths: removing them by hand is the only way
/// out. Step (b) of Decision 10 adds `arks view` and replaces this text.
pub fn view_path_refusal_note(remove: &Path, id: Option<&str>) -> String {
    let later = id
        .map(|id| format!(" (a later arks: `arks view discard {id}`)"))
        .unwrap_or_default();
    format!(
        "this arks has no `view` command, so no view can be running from it; remove `{}` by hand{later}",
        remove.display()
    )
}

/// Fails while a materialized view exists or may be in progress, with
/// [`view_path_refusal_note`]; `kinetic disable --purge` calls it before it
/// changes anything, because the purge removes the lanes lock directory that
/// holds the view locks. It refuses over a view record, over an id-named
/// directory under `arks/views/` without a record, and over a `view-*.lock`
/// in the lanes lock directory (Decisions 10 (4) and 12).
pub fn refuse_purge_while_views_exist(common_dir: &Path) -> Result<(), KineticError> {
    let records = list_view_record_dirs(common_dir)?;
    if let Some(first) = records.first() {
        let id = dir_id(first);
        return Err(KineticError::InvalidOp(format!(
            "refusing to purge Kinetic state: `{}` is a materialized view record ({} in all); {}",
            first.display(),
            records.len(),
            view_path_refusal_note(first, Some(&id)),
        )));
    }
    let mut pending: Vec<(String, PathBuf)> = list_view_dirs_without_record(common_dir)?
        .into_iter()
        .map(|p| (dir_id(&p), p))
        .collect();
    pending.extend(
        list_view_lock_files(common_dir)?
            .into_iter()
            .map(|p| (view_lock_id(&p), p)),
    );
    let Some((id, evidence)) = pending.first() else {
        return Ok(());
    };
    Err(KineticError::InvalidOp(format!(
        "refusing to purge Kinetic state: `{}` is a materialized view in progress or left over ({} in all); {}",
        evidence.display(),
        pending.len(),
        view_path_refusal_note(evidence, Some(id)),
    )))
}

/// `true` for a view lock file name in the lanes lock directory:
/// `view-*.lock` or `view-*.meta`.
pub fn is_view_lock_file_name(name: &str) -> bool {
    name.starts_with(VIEW_LOCK_SLUG_PREFIX) && (name.ends_with(".lock") || name.ends_with(".meta"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const ID: &str = "0190a1b2c3d4e5f60718293a4b5c";

    #[test]
    fn view_id_is_28_lowercase_hex() {
        assert_eq!(ID.len(), VIEW_ID_LEN);
        assert!(is_view_id(ID));
        assert!(!is_view_id(&ID.to_uppercase()));
        assert!(!is_view_id(&ID[..27]));
        assert!(!is_view_id(&format!("{ID}0")));
        assert!(!is_view_id("0190a1b2c3d4e5f60718293a4b5g"));
        for name in VIEW_NON_RECORD_DIR_NAMES {
            assert!(!is_view_id(name));
        }
    }

    #[test]
    fn records_need_an_id_name_and_view_json() {
        let t = TempDir::new().unwrap();
        let common = t.path();
        assert!(list_view_record_dirs(common).unwrap().is_empty());
        let root = views_root(common);
        for name in VIEW_NON_RECORD_DIR_NAMES {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join(VIEW_RECORD_FILE_NAME), b"{}").unwrap();
        }
        // An id directory without a record, and a record under a non-id name.
        fs::create_dir_all(root.join("0190a1b2c3d4e5f60718293a4b5d")).unwrap();
        fs::create_dir_all(root.join("not-a-view")).unwrap();
        fs::write(root.join("not-a-view").join(VIEW_RECORD_FILE_NAME), b"{}").unwrap();
        assert!(list_view_record_dirs(common).unwrap().is_empty());

        fs::create_dir_all(root.join(ID)).unwrap();
        fs::write(root.join(ID).join(VIEW_RECORD_FILE_NAME), b"{}").unwrap();
        assert_eq!(list_view_record_dirs(common).unwrap(), vec![root.join(ID)]);
        assert_eq!(view_blobs_dir(common), root.join(".blobs"));
    }

    #[test]
    fn purge_refusal_covers_records_pending_dirs_and_view_locks() {
        let t = TempDir::new().unwrap();
        let common = t.path();
        let root = views_root(common);
        refuse_purge_while_views_exist(common).unwrap();

        // Non-record names and look-alikes do not block.
        fs::create_dir_all(root.join(".blobs")).unwrap();
        fs::create_dir_all(root.join("not-a-view")).unwrap();
        let locks = crate::lanes::lane_locks_dir(common);
        fs::create_dir_all(&locks).unwrap();
        fs::write(locks.join("lane-view-x.lock"), b"").unwrap();
        fs::write(locks.join(format!("view-{ID}.meta")), b"{}").unwrap();
        refuse_purge_while_views_exist(common).unwrap();

        // A view lock alone: `view discard` after removing the record.
        fs::write(locks.join(format!("view-{ID}.lock")), b"").unwrap();
        let e = refuse_purge_while_views_exist(common)
            .unwrap_err()
            .to_string();
        assert!(e.contains("in progress or left over"), "{e}");
        assert!(
            e.contains(&format!("(a later arks: `arks view discard {ID}`)")),
            "{e}"
        );
        fs::remove_file(locks.join(format!("view-{ID}.lock"))).unwrap();

        // An id directory alone: `view create` before the record.
        fs::create_dir_all(root.join(ID)).unwrap();
        let e = refuse_purge_while_views_exist(common)
            .unwrap_err()
            .to_string();
        assert!(e.contains("in progress or left over"), "{e}");
        assert!(
            e.contains(&format!("(a later arks: `arks view discard {ID}`)")),
            "{e}"
        );

        // With the record it is a view record.
        fs::write(root.join(ID).join(VIEW_RECORD_FILE_NAME), b"{}").unwrap();
        let e = refuse_purge_while_views_exist(common)
            .unwrap_err()
            .to_string();
        assert!(e.contains("view record"), "{e}");
        assert!(
            e.contains(&format!("(a later arks: `arks view discard {ID}`)")),
            "{e}"
        );
    }

    #[test]
    fn view_lock_file_names() {
        assert!(is_view_lock_file_name(&format!("view-{ID}.lock")));
        assert!(is_view_lock_file_name(&format!("view-{ID}.meta")));
        assert!(!is_view_lock_file_name("lane-feature.lock"));
        assert!(!is_view_lock_file_name("ws-view-x.lock"));
        assert!(!is_view_lock_file_name(&format!("view-{ID}.json")));
    }
}
