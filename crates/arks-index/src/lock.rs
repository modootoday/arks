//! L0 index lock (`index.lock` → `index`).
//!
//! Cite: <https://git-scm.com/docs/api-lockfile>
//! Cite: <https://git-scm.com/docs/gitformat-index>

use crate::error::IndexError;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Lock files this process holds through [`hold_index_lock`].
static HELD: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn take_held(lock: &Path) -> bool {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    match held.iter().position(|p| p == lock) {
        Some(i) => {
            held.swap_remove(i);
            true
        }
        None => false,
    }
}

fn lock_failed(lock: &Path) -> IndexError {
    // IDX-001 / LOCK-001 / LOCK-004 honesty: exclusive O_CREAT|O_EXCL;
    // porcelain fail-closed (die class) — no soft skip dialect.
    IndexError::LockFailed(format!(
        "{} (index locked; LOCK-001 exclusive create; LOCK-004 porcelain die-class; retry after the holder finishes — no skip)",
        lock.display()
    ))
}

/// `index.lock` held for a whole read-modify-write of the index.
///
/// The next [`write_index_locked`] for the same index writes through the held
/// lock and releases it; dropping the guard without a write removes the lock.
#[must_use = "the lock is released when the guard is dropped"]
pub struct IndexLockGuard {
    lock: PathBuf,
}

impl Drop for IndexLockGuard {
    fn drop(&mut self) {
        if take_held(&self.lock) {
            let _ = fs::remove_file(&self.lock);
        }
    }
}

/// Take `index.lock` before reading the index, so that two writers cannot
/// both start from the same index and drop each other's update. Git holds the
/// lock the same way (`hold_locked_index` before `read_index`).
/// Cite: <https://git-scm.com/docs/api-lockfile>
pub fn hold_index_lock(index_path: &Path) -> Result<IndexLockGuard, IndexError> {
    if let Some(parent) = index_path.parent() {
        fs::create_dir_all(parent).map_err(|e| IndexError::Io(e.to_string()))?;
    }
    let lock = index_lock_path(index_path);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                lock_failed(&lock)
            } else {
                IndexError::Io(e.to_string())
            }
        })?;
    INDEX_LOCK_CREATIONS.fetch_add(1, Ordering::Relaxed);
    HELD.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(lock.clone());
    Ok(IndexLockGuard { lock })
}

static INDEX_LOCK_CREATIONS: AtomicU64 = AtomicU64::new(0);

/// Number of `index.lock` exclusive creations performed by this process.
pub fn index_lock_creations() -> u64 {
    INDEX_LOCK_CREATIONS.load(Ordering::Relaxed)
}

/// Refuse while another command writes the index, so that no file of the work tree is touched
/// for an index that cannot be written afterwards.
pub fn refuse_locked(index_path: &Path) -> Result<(), IndexError> {
    let lock = index_lock_path(index_path);
    if lock.exists() {
        return Err(lock_failed(&lock));
    }
    Ok(())
}

/// Path of the exclusive lock sibling for `index_path` (`index` → `index.lock`).
pub fn index_lock_path(index_path: &Path) -> PathBuf {
    let mut s = index_path.as_os_str().to_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

/// Write bytes to `index.lock` exclusively, rename over `index_path`.
///
/// Does **not** skip an existing lock (lease ≠ skip Git locks on Git-compat paths).
/// No `fsync` by default — matches stock Git 2.39 when `core.fsync` is unset
/// (same rationale as `arks-refs` lockfile writes; G19 / M17 Pf3-2).
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corefsync>
pub fn write_index_locked(index_path: &Path, payload: &[u8]) -> Result<(), IndexError> {
    update_index_locked(index_path, || Ok(Some(payload.to_vec()))).map(|_| ())
}

/// Take `index.lock`, let `make` give the bytes of the new index, and rename
/// the lock over `index_path`. What `make` reads of the present index cannot
/// change meanwhile. With `None` the index stays and the lock goes; it goes
/// after a failure as well. Returns whether the index was written.
pub fn update_index_locked(
    index_path: &Path,
    make: impl FnOnce() -> Result<Option<Vec<u8>>, IndexError>,
) -> Result<bool, IndexError> {
    if let Some(parent) = index_path.parent() {
        fs::create_dir_all(parent).map_err(|e| IndexError::Io(e.to_string()))?;
    }
    let lock = index_lock_path(index_path);
    // A lock this process already holds for the read-modify-write is written
    // through, not created again.
    let held = take_held(&lock);
    let mut open = OpenOptions::new();
    if held {
        open.write(true).truncate(true);
    } else {
        open.write(true).create_new(true);
    }
    let mut f = open.open(&lock).map_err(|e| {
        if !held && e.kind() == std::io::ErrorKind::AlreadyExists {
            lock_failed(&lock)
        } else {
            IndexError::Io(e.to_string())
        }
    })?;
    if !held {
        INDEX_LOCK_CREATIONS.fetch_add(1, Ordering::Relaxed);
    }
    let written = make().and_then(|payload| match payload {
        Some(bytes) => f
            .write_all(&bytes)
            .map(|()| true)
            .map_err(|e| IndexError::Io(e.to_string())),
        None => Ok(false),
    });
    drop(f);
    let res = match written {
        Ok(true) => fs::rename(&lock, index_path)
            .map(|()| true)
            .map_err(|e| IndexError::Io(e.to_string())),
        other => other,
    };
    if !matches!(res, Ok(true)) {
        let _ = fs::remove_file(&lock);
    }
    res
}
