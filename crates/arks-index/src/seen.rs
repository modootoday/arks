//! What a command has read of an index, compared with the file when the command writes it.
//!
//! `index.lock` keeps two writers apart only while it is held. A command that has given it back,
//! for a hook or after a first write, may meet an index that another process has changed since.
//! It must not write its own state over that.

use crate::error::IndexError;
use crate::index::Index;
use arks_oid::OidKind;
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

thread_local! {
    /// Index files as this thread has read them first since [`forget_seen_indexes`], or written
    /// them.
    static SEEN: RefCell<Vec<(PathBuf, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
}

/// Forget what was read: another program had its turn, such as a hook, and what it has changed
/// belongs to this command. Whatever is read from now on counts.
pub fn forget_seen_indexes() {
    SEEN.with_borrow_mut(Vec::clear);
}

/// The index at `path` is read again before it is written.
pub(crate) fn forget(path: &Path) {
    SEEN.with_borrow_mut(|seen| seen.retain(|(p, _)| p != path));
}

/// This thread writes `bytes`.
pub(crate) fn wrote(path: &Path, bytes: &[u8]) {
    SEEN.with_borrow_mut(|seen| {
        if let Some((_, known)) = seen.iter_mut().find(|(p, _)| p == path) {
            *known = bytes.to_vec();
        }
    });
}

/// Fails when the entries at `path` are no longer those that this thread has seen there. Other
/// file times and extensions do not count.
pub(crate) fn refuse_changed(path: &Path) -> Result<(), IndexError> {
    SEEN.with_borrow(|seen| {
        let Some((_, known)) = seen.iter().find(|(p, _)| p == path) else {
            return Ok(());
        };
        let now = bytes_of(path)?;
        if *known == now || same_entries(known, &now) {
            return Ok(());
        }
        Err(IndexError::Changed)
    })
}

/// No file is an index without entries.
fn bytes_of(path: &Path) -> Result<Vec<u8>, IndexError> {
    match fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        bytes => bytes.map_err(|e| IndexError::Io(e.to_string())),
    }
}

fn same_entries(a: &[u8], b: &[u8]) -> bool {
    let entries = |bytes: &[u8]| {
        if bytes.is_empty() {
            return Some(Vec::new());
        }
        let read = |kind| Index::read(bytes, kind).ok();
        let index = read(OidKind::Sha1).or_else(|| read(OidKind::Sha256));
        index.map(|index| index.entries)
    };
    let (Some(a), Some(b)) = (entries(a), entries(b)) else {
        return false;
    };
    a.len() == b.len()
        && a.iter().zip(&b).all(|(a, b)| {
            (&a.path, a.stage(), a.mode, a.oid) == (&b.path, b.stage(), b.mode, b.oid)
                && a.is_assume_unchanged() == b.is_assume_unchanged()
                && a.flags_extended.unwrap_or(0) == b.flags_extended.unwrap_or(0)
        })
}

impl Index {
    /// [`Self::read_path`] for a command that may write this index: a later write fails when
    /// another process has changed the entries in between.
    pub fn read_path_seen(path: &Path, kind: OidKind) -> Result<Self, IndexError> {
        let bytes = Self::bytes_at(path)?;
        let index = Self::read_at(path, &bytes, kind)?;
        see(path, bytes);
        Ok(index)
    }

    /// There is no index at `path`, and a later write fails when another process has made one.
    pub fn seen_none(path: &Path) {
        see(path, Vec::new());
    }
}

fn see(path: &Path, bytes: Vec<u8>) {
    SEEN.with_borrow_mut(|seen| {
        if !seen.iter().any(|(p, _)| p == path) {
            seen.push((path.to_path_buf(), bytes));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::IndexEntry;
    use arks_oid::Oid;

    fn index(names: &[&str], time: u32) -> Index {
        let entry = |name: &&str| IndexEntry {
            ctime_sec: time,
            ctime_nsec: 0,
            mtime_sec: time,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode: 0o100_644,
            uid: 0,
            gid: 0,
            size: 1,
            oid: Oid::from_hex(&"ab".repeat(20)).unwrap(),
            flags: 0,
            flags_extended: None,
            path: (*name).to_string(),
        };
        Index {
            version: 2,
            entries: names.iter().map(entry).collect(),
            extensions: Vec::new(),
        }
    }

    #[test]
    fn a_change_of_another_process_stops_the_write() {
        const KIND: OidKind = OidKind::Sha1;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        let put = |index: Index| fs::write(&path, index.write(KIND).unwrap()).unwrap();
        let refused = |index: &Index| {
            let refused = index.write_path(&path, KIND);
            assert_eq!(refused, Err(IndexError::Changed));
            assert!(!crate::index_lock_path(&path).exists());
        };
        // Made by another process where there was none.
        Index::seen_none(&path);
        put(index(&["a"], 7));
        let ours = index(&["a", "b"], 7);
        refused(&ours);
        assert_eq!(Index::read_path(&path, KIND).unwrap().entries.len(), 1);

        // Only file times are other ones.
        let path = dir.path().join("second");
        let put = |index: Index| fs::write(&path, index.write(KIND).unwrap()).unwrap();
        put(index(&["a"], 7));
        Index::read_path_seen(&path, KIND).unwrap();
        put(index(&["a"], 8));
        ours.write_path(&path, KIND).unwrap();
        // Our own write is known.
        index(&["a", "b", "c"], 7).write_path(&path, KIND).unwrap();
        put(index(&["a", "b", "d"], 7));
        // A second reading does not hide the change.
        Index::read_path_seen(&path, KIND).unwrap();
        assert_eq!(ours.write_path(&path, KIND), Err(IndexError::Changed));
        assert!(matches!(
            crate::hold_index_lock_as_read(&path),
            Err(IndexError::Changed)
        ));
        assert!(!crate::index_lock_path(&path).exists());
        // With the lock it is read again, and nobody else changes it.
        let _lock = crate::hold_index_lock(&path).unwrap();
        Index::read_path_seen(&path, KIND).unwrap();
        ours.write_path(&path, KIND).unwrap();
    }
}
