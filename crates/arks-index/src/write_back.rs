//! Putting refreshed stat data back into the index file that was read.
//!
//! A reader that compared a file by content knows newer stat data for its
//! entry. Without them the next reader has to compare the file again. Writing
//! them is an offer, not a duty: git-status(1), "BACKGROUND REFRESH".

use crate::entry::IndexEntry;
use crate::error::IndexError;
use crate::form::IndexForm;
use crate::index::Index;
use crate::lock::replace_index;
use crate::seen::wrote;
use arks_oid::OidKind;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::SystemTime;

/// Extensions that a rewrite has to drop and that only git builds again: untracked cache, fsmonitor,
/// and the split of the index in two files.
const NOT_REBUILT: [&[u8; 4]; 3] = [b"UNTR", b"FSMN", b"link"];

/// Which file the index was at one moment. Every writer renames a new file
/// into place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexStamp {
    modified: Option<SystemTime>,
    len: u64,
    inode: u64,
}

impl IndexStamp {
    /// Take it before the index is read.
    pub fn of(index_path: &Path) -> Option<Self> {
        let meta = fs::metadata(index_path).ok()?;
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(&meta);
        #[cfg(not(unix))]
        let inode = 0;
        Some(Self {
            modified: meta.modified().ok(),
            len: meta.len(),
            inode,
        })
    }
}

impl Index {
    /// Write the index if the file at `path` is still the one it was read
    /// from; `self` holds the same entries with newer stat data. The lock is
    /// tried once and held only for the comparison and the write. `Ok(false)`:
    /// another writer was faster, the file has an extension that would be
    /// lost, or `path` is a symbolic link. `unchanged` as in
    /// [`Index::write_path_checked`].
    pub fn write_back(
        &self,
        path: &Path,
        form: IndexForm,
        hash_kind: OidKind,
        read_from: &IndexStamp,
        unchanged: &dyn Fn(&IndexEntry) -> bool,
    ) -> Result<bool, IndexError> {
        let is_link = fs::symlink_metadata(path).is_ok_and(|file| file.is_symlink());
        let mut signatures = self.extensions.iter().map(|e| &e.signature);
        if is_link || signatures.any(|signature| NOT_REBUILT.contains(&signature)) {
            return Ok(false);
        }
        // The entries stay the same, so the cache tree stays right.
        let payload = self
            .without_hidden_edits(path, hash_kind, unchanged)
            .write_in(form, hash_kind, self.cache_tree(hash_kind).as_ref())?;
        replace_index(path, |new| {
            if IndexStamp::of(path).as_ref() != Some(read_from) {
                return Ok(false);
            }
            write_like(path, new, &payload).map_err(|e| IndexError::Io(e.to_string()))?;
            wrote(path, &payload);
            Ok(true)
        })
    }
}

/// Write `new`, which is about to take the place of `old`, and keep the file as it was.
fn write_like(old: &Path, new: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = File::create(new)?;
    #[cfg(unix)]
    {
        let kept = fs::metadata(old)?.permissions();
        if file.metadata()?.permissions() != kept {
            file.set_permissions(kept)?;
        }
    }
    #[cfg(not(unix))]
    let _ = old;
    file.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension::IndexExtension;
    use crate::lock::index_lock_path;

    fn index(size: u32, extension: Option<&[u8; 4]>) -> Index {
        Index {
            version: 2,
            entries: vec![IndexEntry {
                ctime_sec: 1,
                ctime_nsec: 0,
                mtime_sec: 1,
                mtime_nsec: 0,
                dev: 1,
                ino: 2,
                mode: 0o100_644,
                uid: 3,
                gid: 4,
                size,
                oid: arks_oid::Oid::from_hex(&"1".repeat(40)).unwrap(),
                flags: 1,
                flags_extended: None,
                path: "f".into(),
            }],
            extensions: extension
                .map(|signature| IndexExtension {
                    signature: *signature,
                    data: Vec::new(),
                })
                .into_iter()
                .collect(),
        }
    }

    fn size(path: &Path) -> u32 {
        Index::read_path(path, OidKind::Sha1).unwrap().entries[0].size
    }

    #[test]
    fn only_the_file_that_was_read_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        index(1, None).write_path(&path, OidKind::Sha1).unwrap();
        let read = IndexStamp::of(&path).unwrap();
        let back = |new: &Index, stamp: &IndexStamp| {
            new.write_back(&path, IndexForm::default(), OidKind::Sha1, stamp, &|_| true)
        };
        assert!(back(&index(2, None), &read).unwrap());
        assert_eq!(size(&path), 2);
        // The file is another one now.
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        assert!(!back(&index(3, None), &read).unwrap());
        assert_eq!(size(&path), 2);
        assert!(!index_lock_path(&path).exists());
    }

    #[test]
    fn a_lock_or_an_extension_that_would_be_lost_stops_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        index(1, None).write_path(&path, OidKind::Sha1).unwrap();
        let read = IndexStamp::of(&path).unwrap();
        let back = |new: &Index| {
            new.write_back(&path, IndexForm::default(), OidKind::Sha1, &read, &|_| true)
        };
        for signature in NOT_REBUILT {
            assert!(!back(&index(2, Some(signature))).unwrap());
        }
        fs::write(index_lock_path(&path), b"").unwrap();
        assert!(back(&index(2, None)).is_err());
        assert!(index_lock_path(&path).exists());
        assert_eq!(size(&path), 1);
    }
}
