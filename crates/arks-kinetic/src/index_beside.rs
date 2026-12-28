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
use std::time::{Duration, Instant};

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
