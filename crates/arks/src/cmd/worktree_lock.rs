//! The lock on the record of a worktree while `worktree add` makes it.
//!
//! Cite: <https://git-scm.com/docs/git-worktree> (`lock`, `prune`, "DETAILS").

use std::path::{Path, PathBuf};
use std::{fs, io};

/// While this lives, the record has the file `locked`, so that a `prune` or `gc` beside
/// `worktree add` leaves it alone. The file stays for `worktree add --lock`.
pub(crate) struct RecordLock {
    file: PathBuf,
    stays: bool,
}

impl RecordLock {
    /// `reason`: what `--lock` was given.
    pub(crate) fn new(record: &Path, reason: Option<&str>) -> io::Result<Self> {
        let file = record.join("locked");
        fs::write(&file, reason.unwrap_or("initializing"))?;
        Ok(Self {
            file,
            stays: reason.is_some(),
        })
    }
}

impl Drop for RecordLock {
    fn drop(&mut self) {
        if !self.stays {
            // A record that cannot be unlocked here can be with `worktree unlock`.
            let _ = fs::remove_file(&self.file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_is_locked_until_it_is_made() {
        let record = tempfile::tempdir().unwrap();
        let locked = record.path().join("locked");
        let lock = RecordLock::new(record.path(), None).unwrap();
        assert_eq!(fs::read_to_string(&locked).unwrap(), "initializing");
        drop(lock);
        assert!(!locked.exists());
        drop(RecordLock::new(record.path(), Some("why")).unwrap());
        assert_eq!(fs::read_to_string(&locked).unwrap(), "why");
    }
}
