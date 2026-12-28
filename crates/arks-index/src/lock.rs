//! L0 index lock (`index.lock` → `index`).
//!
//! Cite: <https://git-scm.com/docs/api-lockfile>
//! Cite: <https://git-scm.com/docs/gitformat-index>

use crate::error::IndexError;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

fn lock_failed(lock: &Path) -> IndexError {
    // IDX-001 / LOCK-001 / LOCK-004 honesty: exclusive O_CREAT|O_EXCL;
    // porcelain fail-closed (die class) — no soft skip dialect.
    IndexError::LockFailed(format!(
        "{} (index locked; LOCK-001 exclusive create; LOCK-004 porcelain die-class; retry after the holder finishes — no skip)",
        lock.display()
    ))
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
    let mut f = OpenOptions::new()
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
