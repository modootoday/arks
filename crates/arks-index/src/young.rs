//! Entries as young as the index file ("racily clean").
//!
//! A file changed again in the second its entry was made has the same time
//! and, with the same size, the same stat data as the entry. A reader finds
//! that out by the time of the index file: an entry that is not older is
//! compared by content. Writing the index gives it a new time, so an entry
//! taken over from the old index would look old enough from then on. Such an
//! entry is written with the size 0 unless its file still has its content.
//! The size 0 is only in the file. A command that writes the index again from
//! memory still has the size, and the file is young by then, so an entry with
//! the size 0 in the present file is compared again, however old it is.
//! Primary: <https://git-scm.com/docs/racy-git>.

use crate::checksum::Checksum;
use crate::entry::IndexEntry;
use crate::error::IndexError;
use crate::index::Index;
use crate::lock::{is_ours, update_index_locked};
use crate::seen::{refuse_changed, wrote};
use crate::{CacheTree, cmp_entries};
use arks_oid::OidKind;
use std::borrow::Cow;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// `160000`, a submodule: its entry has no file content.
pub(crate) const MODE_GITLINK: u32 = 0o160_000;

impl Index {
    /// Write the index under `index.lock`. For an entry that is taken over
    /// from the present index file and as young as it, or that has the size 0
    /// there, `unchanged` says whether an edit of its file would be hidden:
    /// `false` when the content differs or cannot be compared. Such an entry
    /// gets the size 0, so that the next reader compares the content.
    pub fn write_path_checked(
        &self,
        path: &Path,
        hash_kind: OidKind,
        cache_tree: Option<&CacheTree>,
        checksum: Checksum,
        unchanged: &dyn Fn(&IndexEntry) -> bool,
    ) -> Result<(), IndexError> {
        let locked_before = is_ours(path);
        update_index_locked(path, || {
            if !locked_before {
                refuse_changed(path)?;
            }
            let bytes = self
                .without_hidden_edits(path, hash_kind, unchanged)
                .write_with_checksum(hash_kind, cache_tree, checksum)?;
            wrote(path, &bytes);
            Ok(Some(bytes))
        })
        .map(|_| ())
    }

    fn without_hidden_edits(
        &self,
        path: &Path,
        hash_kind: OidKind,
        unchanged: &dyn Fn(&IndexEntry) -> bool,
    ) -> Cow<'_, Self> {
        let Ok(old_file) = fs::metadata(path) else {
            return Cow::Borrowed(self);
        };
        let mut doubtful = self.young_entries(&old_file);
        // Both tests have to fail; the cheaper one goes first. A command that
        // adds a small file then does not read the old index.
        let bytes: u64 = doubtful
            .iter()
            .map(|&i| u64::from(self.entries[i].size))
            .sum();
        if bytes < old_file.len() {
            doubtful.retain(|&i| !unchanged(&self.entries[i]));
            self.keep_taken_over(&mut doubtful, path, hash_kind);
        } else {
            self.keep_taken_over(&mut doubtful, path, hash_kind);
            doubtful.retain(|&i| !unchanged(&self.entries[i]));
        }
        let marked = self.marked_in(path, hash_kind).into_iter();
        doubtful.extend(marked.filter(|&i| {
            let e = &self.entries[i];
            can_hide_an_edit(e) && !unchanged(e)
        }));
        if doubtful.is_empty() {
            return Cow::Borrowed(self);
        }
        let mut index = self.clone();
        for i in doubtful {
            index.entries[i].size = 0;
        }
        Cow::Owned(index)
    }

    /// Positions of the entries that are not older than the index file. Whole
    /// seconds are compared: a reader may ignore the fractions.
    fn young_entries(&self, old_file: &fs::Metadata) -> Vec<usize> {
        let written = old_file
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        (0..self.entries.len())
            .filter(|&i| {
                let e = &self.entries[i];
                u64::from(e.mtime_sec) >= written && can_hide_an_edit(e)
            })
            .collect()
    }

    /// Leaves the entries that the index file at `path` has as well, with the
    /// same stat data. A file that cannot be read says nothing: then every
    /// entry counts as taken over.
    fn keep_taken_over(&self, positions: &mut Vec<usize>, path: &Path, hash_kind: OidKind) {
        if positions.is_empty() {
            return;
        }
        let Ok(old) = Self::read_path(path, hash_kind) else {
            return;
        };
        positions.retain(|&i| {
            let e = &self.entries[i];
            old.entries
                .binary_search_by(|o| cmp_entries(o, e))
                .is_ok_and(|at| same_stat(&old.entries[at], e))
        });
    }
}

/// An entry of a file whose stat data readers trust.
fn can_hide_an_edit(e: &IndexEntry) -> bool {
    e.stage() == 0 && e.size != 0 && !e.is_skip_worktree() && e.mode != MODE_GITLINK
}

fn same_stat(a: &IndexEntry, b: &IndexEntry) -> bool {
    a.size == b.size && same_but_size(a, b)
}

pub(crate) fn same_but_size(a: &IndexEntry, b: &IndexEntry) -> bool {
    let stat = |e: &IndexEntry| {
        (
            (e.ctime_sec, e.ctime_nsec, e.mtime_sec, e.mtime_nsec),
            (e.dev, e.ino, e.uid, e.gid),
        )
    };
    a.oid == b.oid && stat(a) == stat(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::index_lock_path;
    use std::time::{Duration, SystemTime};

    const WRITTEN: u32 = 1_700_000_000;

    fn entry(path: &str, mtime_sec: u32) -> IndexEntry {
        IndexEntry {
            ctime_sec: mtime_sec,
            ctime_nsec: 0,
            mtime_sec,
            mtime_nsec: 5,
            dev: 1,
            ino: 2,
            mode: 0o100_644,
            uid: 3,
            gid: 4,
            size: 7,
            oid: arks_oid::Oid::from_hex(&"1".repeat(40)).unwrap(),
            flags: path.len() as u16,
            flags_extended: None,
            path: path.into(),
        }
    }

    fn index(entries: Vec<IndexEntry>) -> Index {
        Index {
            version: 2,
            entries,
            extensions: Vec::new(),
        }
    }

    /// `old` written at `WRITTEN`, then `new` over it; the sizes in the file.
    fn sizes(old: Vec<IndexEntry>, new: Vec<IndexEntry>, unchanged: bool) -> Vec<u32> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        index(old).write_path(&path, OidKind::Sha1).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::new(u64::from(WRITTEN), 999))
            .unwrap();
        index(new)
            .write_path_checked(&path, OidKind::Sha1, None, Checksum::OfTheContent, &|_| {
                unchanged
            })
            .unwrap();
        let read = Index::read_path(&path, OidKind::Sha1).unwrap();
        read.entries.iter().map(|e| e.size).collect()
    }

    #[test]
    fn an_entry_as_young_as_the_old_index_is_marked() {
        let all = || {
            vec![
                entry("a-older", WRITTEN - 1),
                entry("b-same", WRITTEN),
                entry("c-newer", WRITTEN + 1),
            ]
        };
        assert_eq!(sizes(all(), all(), false), [7, 0, 0]);
        assert_eq!(sizes(all(), all(), true), [7, 7, 7]);
    }

    #[test]
    fn an_entry_made_for_this_index_is_not_marked() {
        let mut fresh = entry("a", WRITTEN + 1);
        fresh.ino = 9;
        assert_eq!(sizes(vec![entry("a", WRITTEN)], vec![fresh], false), [7]);
        assert_eq!(sizes(vec![], vec![entry("a", WRITTEN)], false), [7]);
    }

    /// The second write from the same memory finds a file that is young, and in which
    /// the entry has the size 0. That is also so when something else wrote the file.
    #[test]
    fn an_entry_with_size_0_in_the_file_is_compared_again() {
        let sizes = |path: &Path| -> Vec<u32> {
            let read = Index::read_path(path, OidKind::Sha1).unwrap();
            read.entries.iter().map(|e| e.size).collect()
        };
        for version in [2, 4] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("index");
            let mut memory = index(vec![entry("a", WRITTEN), entry("a-long/name", WRITTEN)]);
            memory.version = version;
            let write = |i: &Index, unchanged: bool| {
                i.write_path_checked(&path, OidKind::Sha1, None, Checksum::OfTheContent, &|_| {
                    unchanged
                })
                .unwrap();
            };
            write(&memory, false);
            assert_eq!(sizes(&path), [7, 7]);
            let time = SystemTime::UNIX_EPOCH + Duration::new(u64::from(WRITTEN), 999);
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(time).unwrap();
            let mut other = memory.clone();
            other.entries.push(entry("b", WRITTEN - 1));
            write(&other, false);
            assert_eq!(sizes(&path), [0, 0, 7]);
            write(&memory, false);
            assert_eq!(sizes(&path), [0, 0]);
            write(&memory, true);
            assert_eq!(sizes(&path), [7, 7]);
        }
    }

    #[test]
    fn a_submodule_is_not_marked() {
        let mut sub = entry("sub", WRITTEN);
        sub.mode = MODE_GITLINK;
        assert_eq!(sizes(vec![sub.clone()], vec![sub], false), [7]);
    }

    #[test]
    fn the_lock_goes_when_the_index_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        let unsorted = index(vec![entry("b", 1), entry("a", 1)]);
        assert!(unsorted.write_path(&path, OidKind::Sha1).is_err());
        assert!(!update_index_locked(&path, || Ok(None)).unwrap());
        assert!(!index_lock_path(&path).exists());
        assert!(!path.exists());
    }
}
