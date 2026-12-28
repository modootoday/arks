//! An index file that a command changes for a while and puts back.

use crate::error::IndexError;
use crate::lock::replace_index;
use crate::seen::{refuse_changed, wrote};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The bytes of an index file and its time.
///
/// The time comes back too: entries as young as the index are recognised by
/// it, and with a later one an edit made in the second of its entry looks
/// clean. Cite: <https://git-scm.com/docs/racy-git>
pub struct SavedIndex {
    path: PathBuf,
    bytes: Vec<u8>,
    time: Option<SystemTime>,
}

fn time_of(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

impl SavedIndex {
    /// `None` when there is no index file.
    pub fn take(path: &Path) -> Option<Self> {
        let time = time_of(path);
        Some(Self {
            path: path.to_path_buf(),
            bytes: fs::read(path).ok()?,
            time,
        })
    }

    /// Put the file back through `index.lock`. The lock has the old time
    /// before it gets the name of the index, so nobody sees the old entries
    /// under a new time.
    pub fn put_back(&self) -> Result<(), IndexError> {
        if time_of(&self.path) == self.time
            && fs::read(&self.path).is_ok_and(|now| now == self.bytes)
        {
            return Ok(());
        }
        replace_index(&self.path, |file| {
            refuse_changed(&self.path)?;
            self.fill(file).map_err(|e| IndexError::Io(e.to_string()))?;
            Ok(true)
        })?;
        wrote(&self.path, &self.bytes);
        Ok(())
    }

    fn fill(&self, file: &Path) -> std::io::Result<()> {
        let mut file = File::create(file)?;
        file.write_all(&self.bytes)?;
        self.time.map_or(Ok(()), |time| file.set_modified(time))
    }
}

#[cfg(test)]
mod tests {
    use super::SavedIndex;
    use crate::lock::index_lock_path;
    use std::fs;
    use std::time::{Duration, SystemTime};

    #[test]
    fn bytes_and_time_come_back_and_a_lock_of_another_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        assert!(SavedIndex::take(&path).is_none());
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::write(&path, b"old").unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(then).unwrap();
        drop(file);
        let saved = SavedIndex::take(&path).unwrap();

        fs::write(&path, b"new").unwrap();
        let lock = index_lock_path(&path);
        fs::write(&lock, b"held").unwrap();
        assert!(saved.put_back().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read(&lock).unwrap(), b"held");

        fs::remove_file(&lock).unwrap();
        saved.put_back().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), then);
        assert!(!lock.exists());

        // The same bytes under a later time are put back as well.
        fs::write(&path, b"old").unwrap();
        saved.put_back().unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), then);
    }
}
