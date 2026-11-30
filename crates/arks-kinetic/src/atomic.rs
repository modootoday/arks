//! Crash-consistent atomic filesystem helpers and SHA-256 content addressing.
//!
//! Uses unique sibling `.tmp` files (`pid` + monotonic counter) followed by
//! `sync_all()` and atomic `rename()` so concurrent multi-process writers never
//! collide or leave torn files on Linux, macOS, or Windows.

use crate::error::KineticError;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Compute lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Current UTC Unix timestamp in milliseconds (saturating at 0).
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Write `bytes` atomically to `path` via a unique sibling `.tmp` file.
///
/// Creates parent directories if missing. Handles Windows rename-over-existing
/// semantics safely without leaving `.tmp` residue.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), KineticError> {
    write_atomic_inner(path, bytes, true)
}

/// Atomic sibling-temp write without `fsync`, suitable for reconstructible caches and
/// ephemeral workspace records where `K-Journal` remains the fsync'd durability boundary.
pub fn write_atomic_nosync(path: &Path, bytes: &[u8]) -> Result<(), KineticError> {
    write_atomic_inner(path, bytes, false)
}

fn write_atomic_inner(path: &Path, bytes: &[u8], do_sync: bool) -> Result<(), KineticError> {
    if let Some(parent) = path.parent() {
        if !parent.is_dir() {
            fs::create_dir_all(parent)?;
        }
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("kinetic");
    let tmp = path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        if do_sync {
            f.sync_all()?;
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(KineticError::Io(format!(
            "write temp {}: {err}",
            tmp.display()
        )));
    }

    match fs::rename(&tmp, path) {
        Ok(()) => {
            if do_sync {
                sync_parent_dir(path);
            }
            Ok(())
        }
        Err(first_err) => {
            #[cfg(windows)]
            let mut last_err = first_err;
            #[cfg(not(windows))]
            let last_err = first_err;
            #[cfg(windows)]
            {
                // On Windows NTFS, replacing an existing file under multi-thread
                // contention can hit ERROR_ACCESS_DENIED (5) or ERROR_SHARING_VIOLATION (32).
                // Never unlink `path` first (that creates a non-atomic visibility gap);
                // retry `fs::rename(&tmp, path)` directly with backoff.
                for attempt in 0..16u64 {
                    std::thread::sleep(std::time::Duration::from_millis(1 + (attempt % 5)));
                    match fs::rename(&tmp, path) {
                        Ok(()) => return Ok(()),
                        Err(err) => last_err = err,
                    }
                }
            }
            let _ = fs::remove_file(&tmp);
            Err(KineticError::Io(format!(
                "atomic rename {} -> {}: {last_err}",
                tmp.display(),
                path.display()
            )))
        }
    }
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) {}

/// Write content-addressed `bytes` under `dir/<id>.<ext>` idempotently.
///
/// If the target file already exists, returns immediately (safe under concurrent
/// multi-process writes of identical content).
pub fn write_content_addressed(
    dir: &Path,
    id: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<(), KineticError> {
    if !dir.is_dir() {
        fs::create_dir_all(dir)?;
    }
    let path = if ext.is_empty() {
        dir.join(id)
    } else {
        dir.join(format!("{id}.{ext}"))
    };
    if path.is_file() {
        return Ok(());
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{id}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(KineticError::Io(format!(
            "write content-addressed temp {}: {err}",
            tmp.display()
        )));
    }
    if path.is_file() {
        let _ = fs::remove_file(&tmp);
        return Ok(());
    }
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        if path.is_file() {
            return Ok(());
        }
        return Err(KineticError::Io(format!(
            "rename content-addressed {}: {err}",
            path.display()
        )));
    }
    sync_parent_dir(&path);
    Ok(())
}

/// Remove a file ignoring `NotFound` (idempotent under concurrent cleanup).
///
/// On Windows NTFS, concurrent unlinks of the same file can transiently return
/// `ERROR_ACCESS_DENIED` (5, `STATUS_DELETE_PENDING`) or `ERROR_SHARING_VIOLATION` (32);
/// retry briefly and propagate any persistent non-`NotFound` error.
pub fn remove_file_if_exists(path: &Path) -> Result<(), KineticError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        #[cfg(windows)]
        Err(mut last_err)
            if last_err.kind() == std::io::ErrorKind::PermissionDenied
                || matches!(last_err.raw_os_error(), Some(5) | Some(32)) =>
        {
            for attempt in 0..20u64 {
                std::thread::sleep(std::time::Duration::from_millis(1 + (attempt % 5)));
                match fs::remove_file(path) {
                    Ok(()) => return Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::PermissionDenied
                            || matches!(e.raw_os_error(), Some(5) | Some(32)) =>
                    {
                        last_err = e;
                        continue;
                    }
                    Err(e) => {
                        return Err(KineticError::Io(format!("remove {}: {e}", path.display())));
                    }
                }
            }
            Err(KineticError::Io(format!(
                "remove {}: {last_err}",
                path.display()
            )))
        }
        Err(err) => Err(KineticError::Io(format!(
            "remove {}: {err}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn write_atomic_overwrites_cleanly_and_leaves_no_tmp() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("state.json");
        write_atomic(&target, b"v1").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"v1");
        write_atomic(&target, b"v2").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"v2");
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn remove_file_if_exists_ignores_missing_and_propagates_non_not_found() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("absent.json");
        assert!(remove_file_if_exists(&missing).is_ok());

        let subdir = dir.path().join("not-a-file");
        fs::create_dir(&subdir).unwrap();
        assert!(remove_file_if_exists(&subdir).is_err());
    }
}
