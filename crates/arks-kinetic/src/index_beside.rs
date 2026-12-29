//! The index beside other commands: its lock, and what it was when a Kinetic command began.
//!
//! The command works for a while before it writes the index. What another command has staged
//! meanwhile is told apart by the note from what was staged before.

use crate::error::KineticError;
use arks_index::{Index, IndexError, IndexLockGuard};
use arks_oid::OidKind;
use arks_repo::Repository;
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

thread_local! {
    static NOTED: RefCell<Option<(PathBuf, Vec<u8>)>> = const { RefCell::new(None) };
}

/// Note the index file at `path`: when a command begins, and after each write of its own.
pub fn note_index(path: &Path) {
    let bytes = fs::read(path).unwrap_or_default();
    NOTED.set(Some((path.to_path_buf(), bytes)));
}

/// The noted index, when the file at `path` is no longer the same.
pub fn index_before_a_change(path: &Path, kind: OidKind) -> Option<Index> {
    NOTED.with_borrow(|noted| {
        let (_, bytes) = noted.as_ref().filter(|(noted, _)| noted == path)?;
        if fs::read(path).unwrap_or_default() == *bytes {
            return None;
        }
        if bytes.is_empty() {
            return Some(Index {
                version: 2,
                entries: Vec::new(),
                extensions: Vec::new(),
            });
        }
        Index::read(bytes, kind).ok()
    })
}

pub(crate) fn not_synced(why: IndexError) -> KineticError {
    KineticError::Io(format!("sync index: {why}"))
}

/// Taken before the files of the work tree change: a lock that stays ends the command there.
pub(crate) fn hold_index(repo: &Repository) -> Result<IndexLockGuard, KineticError> {
    let (lock, _) = lock_and_read_index(&repo.index_path(), repo.oid_kind()).map_err(not_synced)?;
    Ok(lock)
}

/// The index for a Kinetic command that writes it, or `None` without one that can be read. The
/// lock is taken first, and stays until the guard goes: what another command stages before is in
/// this reading, and it stages nothing after.
pub fn lock_and_read_index(
    index_path: &Path,
    kind: OidKind,
) -> Result<(IndexLockGuard, Option<Index>), IndexError> {
    let lock = wait_for_index_lock(index_path)?;
    Ok((lock, Index::read_path(index_path, kind).ok()))
}

/// The index for a scan of the work tree, and its time in seconds: 0 without an index. A scan
/// takes no lock, since commands that only show something and commands that run hooks, which may
/// stage, scan too. So the time is asked for first: with that of a later index an edit that is
/// as old as the entry could pass for no change
/// ([racy-git](https://git-scm.com/docs/racy-git)).
pub(crate) fn read_index_and_time(index_path: &Path, kind: OidKind) -> (u32, Option<Index>) {
    time_before(index_path, || Index::read_path(index_path, kind).ok())
}

fn time_before<T>(index_path: &Path, read: impl FnOnce() -> T) -> (u32, T) {
    let time = fs::metadata(index_path).and_then(|m| m.modified()).ok();
    let since = time.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    (since.map_or(0, |d| d.as_secs() as u32), read())
}

/// Another writer gets up to five seconds to finish.
fn wait_for_index_lock(index_path: &Path) -> Result<IndexLockGuard, IndexError> {
    let started = Instant::now();
    let mut attempt = 0u64;
    loop {
        match arks_index::keep_index_lock(index_path) {
            Err(IndexError::LockFailed(_)) if started.elapsed() < Duration::from_secs(5) => {
                attempt = attempt.saturating_add(1);
                let jitter = (attempt * 19) % 45;
                std::thread::sleep(Duration::from_millis((20 + jitter).min(90)));
            }
            lock => return lock,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::time_before;
    use std::fs;
    use std::time::{Duration, UNIX_EPOCH};

    /// Another command writes the index while it is read: the time is the earlier one.
    #[test]
    fn the_time_of_the_index_is_from_before_the_reading() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index");
        let written_at = |seconds: u64| {
            fs::write(&index, "index").unwrap();
            let file = fs::File::options().write(true).open(&index).unwrap();
            let time = UNIX_EPOCH + Duration::from_secs(seconds);
            file.set_modified(time).unwrap();
        };
        assert_eq!(time_before(&index, || written_at(1000)).0, 0);
        assert_eq!(time_before(&index, || written_at(2000)).0, 1000);
    }
}
