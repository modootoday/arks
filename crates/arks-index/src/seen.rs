//! What a command has read of an index, compared with the file when the command writes it.
//!
//! `index.lock` keeps two writers apart only while it is held. A command that has given it back,
//! for a hook or after a first write, may meet an index that another process has changed since.
//! It must not write its own state over that.

use crate::error::IndexError;
use crate::index::Index;
use arks_oid::OidKind;
use std::cell::RefCell;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

/// An index that was read before its lock was taken.
struct First {
    path: PathBuf,
    /// The file as it was; `None` when there was none.
    file: Option<(Metadata, Vec<u8>)>,
}

thread_local! {
    /// What [`Index::read_path_first`] has read, until this thread writes the index.
    static FIRST: RefCell<Option<First>> = const { RefCell::new(None) };

    /// Index files as this thread has read them first since [`forget_seen_indexes`], or written
    /// them.
    static SEEN: RefCell<Vec<(PathBuf, Vec<u8>)>> = const { RefCell::new(Vec::new()) };

    /// Index files that this thread may put back, each with whether another process has changed
    /// the entries since.
    static SAVED: RefCell<Vec<(PathBuf, bool)>> = const { RefCell::new(Vec::new()) };
}

/// This thread may put `bytes` back.
pub(crate) fn save(path: &Path, bytes: Vec<u8>) {
    let_go(path);
    SAVED.with_borrow_mut(|saved| saved.push((path.to_path_buf(), false)));
    see(path, bytes);
}

/// It does not put the index at `path` back any more.
pub(crate) fn let_go(path: &Path) {
    SAVED.with_borrow_mut(|saved| saved.retain(|(p, _)| p != path));
}

/// Fails when another process has changed the entries at `path` since [`save`], also when this
/// thread has written the index after that.
pub(crate) fn refuse_put_back(path: &Path) -> Result<(), IndexError> {
    if SAVED.with_borrow(|saved| saved.iter().any(|(p, changed)| p == path && *changed)) {
        return Err(IndexError::Changed);
    }
    refuse_changed(path)
}

/// The lock of the index at `path` was taken: the file counts as it is now, and what another
/// process has changed before is remembered for [`refuse_put_back`].
pub(crate) fn start_again(path: &Path) {
    let changed = refuse_changed(path) == Err(IndexError::Changed);
    forget(path);
    let is_saved = SAVED.with_borrow_mut(|saved| {
        let entry = saved.iter_mut().find(|(p, _)| p == path);
        entry.is_some_and(|(_, known)| {
            *known |= changed;
            true
        })
    });
    if let (true, Ok(bytes)) = (is_saved, bytes_of(path)) {
        see(path, bytes);
    }
}

/// Forget what was read: another program had its turn, such as a hook, and what it has changed
/// belongs to this command. Whatever is read from now on counts.
pub fn forget_seen_indexes() {
    SEEN.with_borrow_mut(Vec::clear);
}

/// The index at `path` is read again before it is written.
pub(crate) fn forget(path: &Path) {
    SEEN.with_borrow_mut(|seen| seen.retain(|(p, _)| p != path));
    end_first(path);
}

/// The file at `path` counts again, not what was read of it before the lock was taken.
pub(crate) fn end_first(path: &Path) {
    FIRST.with_borrow_mut(|first| {
        if first.as_ref().is_some_and(|first| first.path == path) {
            *first = None;
        }
    });
}

/// The data of the index file at `path`, or of the one that [`Index::read_path_first`] has read.
pub fn index_metadata(path: &Path) -> std::io::Result<Metadata> {
    let first = FIRST.with_borrow(|first| {
        let first = first.as_ref().filter(|first| first.path == path)?;
        Some(first.file.as_ref().map(|(data, _)| data.clone()))
    });
    match first {
        Some(data) => data.ok_or_else(|| std::io::ErrorKind::NotFound.into()),
        None => fs::metadata(path),
    }
}

/// This thread writes `bytes`.
pub(crate) fn wrote(path: &Path, bytes: &[u8]) {
    end_first(path);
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

/// The kind of object names is not known here; an index of one kind hardly ever reads as one of
/// the other.
fn same_entries(a: &[u8], b: &[u8]) -> bool {
    [OidKind::Sha1, OidKind::Sha256]
        .into_iter()
        .any(|kind| same_entries_of(a, b, kind))
}

fn same_entries_of(a: &[u8], b: &[u8], kind: OidKind) -> bool {
    let entries = |bytes: &[u8]| {
        if bytes.is_empty() {
            return Some(Vec::new());
        }
        Index::read(bytes, kind).ok().map(|index| index.entries)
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
    /// Read the index for a command that takes the lock only afterwards, and goes on with this
    /// reading. Every reading of this thread gives the same until it writes the index, or takes
    /// the lock with [`crate::hold_index_lock`].
    pub fn read_path_first(path: &Path, kind: OidKind) -> Result<Self, IndexError> {
        forget(path);
        let file = match fs::metadata(path) {
            Ok(data) if data.is_file() => Some((data, Self::bytes_at(path)?)),
            _ => None,
        };
        let path = path.to_path_buf();
        let index = first_of(&path, file.as_ref(), kind);
        FIRST.set(Some(First { path, file }));
        index
    }

    /// The index at `path` counts as one without entries for this thread, until it writes the
    /// index or gives its lock back.
    pub fn count_as_empty(path: &Path) {
        forget(path);
        let path = path.to_path_buf();
        FIRST.set(Some(First { path, file: None }));
    }

    /// What [`Self::read_path_first`] has read of `path`, when it still counts.
    pub fn first_read(path: &Path, kind: OidKind) -> Option<Result<Self, IndexError>> {
        FIRST.with_borrow(|first| {
            let first = first.as_ref().filter(|first| first.path == path)?;
            Some(first_of(path, first.file.as_ref(), kind))
        })
    }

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

fn first_of(
    path: &Path,
    file: Option<&(Metadata, Vec<u8>)>,
    kind: OidKind,
) -> Result<Index, IndexError> {
    match file {
        Some((_, bytes)) => Index::read_at(path, bytes, kind),
        None => Ok(Index {
            version: 2,
            entries: Vec::new(),
            extensions: Vec::new(),
        }),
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
    fn what_was_read_before_the_lock_counts_until_the_write() {
        const KIND: OidKind = OidKind::Sha1;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        let put = |index: Index| fs::write(&path, index.write(KIND).unwrap()).unwrap();
        let names = |index: Index| {
            index
                .entries
                .into_iter()
                .map(|e| e.path)
                .collect::<Vec<_>>()
        };
        let first = || Index::first_read(&path, KIND).map(|index| names(index.unwrap()));
        // There was no index, and another process makes one before the lock is taken.
        assert_eq!(names(Index::read_path_first(&path, KIND).unwrap()), [""; 0]);
        put(index(&["a"], 7));
        assert_eq!(first(), Some(Vec::new()));
        assert!(index_metadata(&path).is_err());

        assert_eq!(names(Index::read_path_first(&path, KIND).unwrap()), ["a"]);
        let size = index_metadata(&path).unwrap().len();
        put(index(&["a", "b"], 7));
        let lock = crate::keep_index_lock_after_reading(&path).unwrap();
        assert_eq!(first(), Some(vec!["a".to_string()]));
        assert_eq!(index_metadata(&path).unwrap().len(), size);
        // Written over, and from now on the file counts.
        index(&["a", "c"], 7).write_path(&path, KIND).unwrap();
        assert_eq!(first(), None);
        assert_eq!(names(Index::read_path(&path, KIND).unwrap()), ["a", "c"]);
        drop(lock);

        // Without a write it ends with the lock, and with a lock that somebody else has.
        Index::read_path_first(&path, KIND).unwrap();
        drop(crate::keep_index_lock_after_reading(&path).unwrap());
        assert_eq!(first(), None);
        Index::read_path_first(&path, KIND).unwrap();
        fs::write(crate::index_lock_path(&path), b"").unwrap();
        assert!(crate::keep_index_lock_after_reading(&path).is_err());
        assert_eq!(first(), None);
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
