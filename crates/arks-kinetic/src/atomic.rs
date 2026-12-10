//! Crash-consistent atomic filesystem helpers and SHA-256 content addressing.
//!
//! Uses unique sibling `.tmp` files (`pid` + monotonic counter) followed by
//! `sync_all()` and atomic `rename()` so concurrent multi-process writers never
//! collide or leave torn files on Linux, macOS, or Windows.

use crate::error::KineticError;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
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

/// Normalize a Windows symlink target to POSIX forward slashes matching
/// Git for Windows `mingw_readlink` (`\\?\` prefix stripped, `\` -> `/`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn normalize_windows_symlink_target(s: &str) -> String {
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(s);
    stripped.replace('\\', "/")
}

/// Current UTC Unix timestamp in milliseconds (saturating at 0).
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Value of `ARKS_TEST_FSYNC` that turns `fsync` off: `0`, `false`, `no`, or `off`.
/// Unset, empty, or anything else keeps it on.
fn fsync_switch_is_on(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "no" | "off")
    )
}

/// Whether durable Kinetic writes call `fsync`. On unless `ARKS_TEST_FSYNC`
/// turns it off for a test run on storage where `fsync` is slow; the atomic
/// rename is kept either way. Read once per process.
///
/// Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Test switch).
pub fn fsync_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| fsync_switch_is_on(std::env::var("ARKS_TEST_FSYNC").ok().as_deref()))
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
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.is_dir()
    {
        fs::create_dir_all(parent)?;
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
        if do_sync && fsync_enabled() {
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
                sync_parent_dir(path)?;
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
                        Ok(()) => {
                            if do_sync {
                                sync_parent_dir(path)?;
                            }
                            return Ok(());
                        }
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
fn is_benign_dir_sync_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
    ) {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        // EBADF (9), EINVAL (22), EROFS (30), EOPNOTSUPP (95)
        matches!(err.raw_os_error(), Some(9 | 22 | 30 | 95))
    }
    #[cfg(target_os = "macos")]
    {
        // EBADF (9), EINVAL (22), EROFS (30), ENOTSUP (45), EOPNOTSUPP (102)
        matches!(err.raw_os_error(), Some(9 | 22 | 30 | 45 | 102))
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        // EBADF (9), EINVAL (22), EROFS (30)
        matches!(err.raw_os_error(), Some(9 | 22 | 30))
    }
}

/// Synchronize the parent directory entry for `path` so atomic renames survive power loss.
///
/// On Unix, ignores only benign filesystem-does-not-support-directory-fsync errors and
/// propagates real I/O failures (`ENOENT`, `EIO`, `ENOSPC`, etc.). On non-Unix targets,
/// returns `Ok(())`.
#[cfg(unix)]
pub fn sync_parent_dir(path: &Path) -> Result<(), KineticError> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() || !fsync_enabled() {
        return Ok(());
    }
    let dir = match File::open(parent) {
        Ok(d) => d,
        Err(err) if is_benign_dir_sync_error(&err) => return Ok(()),
        Err(err) => {
            return Err(KineticError::Io(format!(
                "open parent dir {} for sync: {err}",
                parent.display()
            )));
        }
    };
    match dir.sync_all() {
        Ok(()) => Ok(()),
        Err(err) if is_benign_dir_sync_error(&err) => Ok(()),
        Err(err) => Err(KineticError::Io(format!(
            "sync parent dir {}: {err}",
            parent.display()
        ))),
    }
}

/// Synchronize the parent directory entry for `path` (no-op on non-Unix platforms).
#[cfg(not(unix))]
pub fn sync_parent_dir(_path: &Path) -> Result<(), KineticError> {
    Ok(())
}

#[cfg(windows)]
fn is_windows_transient_fs_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5 | 32))
}

/// Read `path`, returning `Ok(None)` if it does not exist.
///
/// On Windows NTFS, concurrent unlink or atomic replacement can transiently return
/// `ERROR_ACCESS_DENIED` (5, `STATUS_DELETE_PENDING`) or `ERROR_SHARING_VIOLATION` (32);
/// retry briefly and return `Ok(None)` if the file transitions to `NotFound`, propagating
/// any persistent I/O error.
pub fn read_file_if_exists_retrying(path: &Path) -> Result<Option<Vec<u8>>, KineticError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        #[cfg(windows)]
        Err(mut last_err) if is_windows_transient_fs_error(&last_err) => {
            for attempt in 0..20u64 {
                std::thread::sleep(std::time::Duration::from_millis(1 + (attempt % 5)));
                match fs::read(path) {
                    Ok(bytes) => return Ok(Some(bytes)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) if is_windows_transient_fs_error(&e) => {
                        last_err = e;
                        continue;
                    }
                    Err(e) => {
                        return Err(KineticError::Io(format!("read {}: {e}", path.display())));
                    }
                }
            }
            Err(KineticError::Io(format!(
                "read {}: {last_err}",
                path.display()
            )))
        }
        Err(err) => Err(KineticError::Io(format!("read {}: {err}", path.display()))),
    }
}

/// Return `true` iff `path` already exists as a regular file with exact length and bytes matching `expected`.
///
/// Handles transient `NotFound` and Windows NTFS `ERROR_ACCESS_DENIED` (5) /
/// `ERROR_SHARING_VIOLATION` (32) cleanly under concurrent writers or pruners.
fn existing_file_matches(path: &Path, expected: &[u8]) -> bool {
    let meta = match fs::metadata(path) {
        Ok(m) => Some(m),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
        #[cfg(windows)]
        Err(err) if is_windows_transient_fs_error(&err) => {
            let mut resolved = None;
            for attempt in 0..20u64 {
                std::thread::sleep(std::time::Duration::from_millis(1 + (attempt % 5)));
                match fs::metadata(path) {
                    Ok(m) => {
                        resolved = Some(m);
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
                    Err(e) if is_windows_transient_fs_error(&e) => continue,
                    Err(_) => return false,
                }
            }
            resolved
        }
        Err(_) => return false,
    };
    let Some(meta) = meta else {
        return false;
    };
    if !meta.is_file() || meta.len() != expected.len() as u64 {
        return false;
    }
    matches!(
        read_file_if_exists_retrying(path),
        Ok(Some(bytes)) if bytes.as_slice() == expected
    )
}

/// Write content-addressed `bytes` under `dir/<id>.<ext>` idempotently.
///
/// Fast-returns `Ok(())` (after syncing the parent directory so dependent heads never
/// sync ahead of an unsynced directory entry) only when the target file already exists
/// with identical length and exact byte content. If an existing target file is truncated
/// or bitflip-corrupted, writes a fresh `fsync`'d sibling `.tmp` file and atomically
/// renames it over the target to heal corruption.
pub fn write_content_addressed(
    dir: &Path,
    id: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<(), KineticError> {
    if !dir.as_os_str().is_empty() && !dir.is_dir() {
        fs::create_dir_all(dir)?;
    }
    let path = if ext.is_empty() {
        dir.join(id)
    } else {
        dir.join(format!("{id}.{ext}"))
    };
    if existing_file_matches(&path, bytes) {
        sync_parent_dir(&path)?;
        return Ok(());
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{id}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        if fsync_enabled() {
            f.sync_all()?;
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = remove_file_if_exists(&tmp);
        return Err(KineticError::Io(format!(
            "write content-addressed temp {}: {err}",
            tmp.display()
        )));
    }
    if existing_file_matches(&path, bytes) {
        let _ = remove_file_if_exists(&tmp);
        sync_parent_dir(&path)?;
        return Ok(());
    }
    match fs::rename(&tmp, &path) {
        Ok(()) => {
            sync_parent_dir(&path)?;
            Ok(())
        }
        Err(first_err) => {
            if existing_file_matches(&path, bytes) {
                let _ = remove_file_if_exists(&tmp);
                sync_parent_dir(&path)?;
                return Ok(());
            }
            #[cfg(windows)]
            let mut last_err = first_err;
            #[cfg(not(windows))]
            let last_err = first_err;
            #[cfg(windows)]
            {
                for attempt in 0..16u64 {
                    std::thread::sleep(std::time::Duration::from_millis(1 + (attempt % 5)));
                    match fs::rename(&tmp, &path) {
                        Ok(()) => {
                            sync_parent_dir(&path)?;
                            return Ok(());
                        }
                        Err(err) => {
                            if existing_file_matches(&path, bytes) {
                                let _ = remove_file_if_exists(&tmp);
                                sync_parent_dir(&path)?;
                                return Ok(());
                            }
                            last_err = err;
                        }
                    }
                }
            }
            let _ = remove_file_if_exists(&tmp);
            if existing_file_matches(&path, bytes) {
                sync_parent_dir(&path)?;
                return Ok(());
            }
            Err(KineticError::Io(format!(
                "rename content-addressed {}: {last_err}",
                path.display()
            )))
        }
    }
}

/// Write content-addressed `bytes` atomically (`sync_all` + parent dir sync) into the
/// 2-hex sharded path `dir/<id[..2]>/<id[2..]>.<ext>`, creating the 2-hex bucket directory
/// if missing.
pub fn write_content_addressed_sharded(
    dir: &Path,
    id: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<PathBuf, KineticError> {
    let path = crate::format::sharded_object_path(dir, id, ext)?;
    let Some(shard_dir) = path.parent() else {
        return Err(KineticError::InvalidFormat(format!(
            "sharded path `{}` has no parent directory",
            path.display()
        )));
    };
    if !shard_dir.is_dir() {
        fs::create_dir_all(shard_dir)?;
    }
    write_content_addressed(shard_dir, &id[2..], ext, bytes)?;
    sync_parent_dir(shard_dir)?;
    Ok(path)
}

fn clean_orphan_tmp_files_flat(dir: &Path) -> Result<usize, KineticError> {
    let entries = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };
    let mut removed = 0usize;
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.ends_with(".tmp") {
            continue;
        }
        let is_file = match entry.file_type() {
            Ok(ft) => ft.is_file(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => return Err(err.into()),
        };
        if !is_file {
            continue;
        }
        if remove_file_if_exists_counted(&entry.path())? {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Remove orphaned temporary files in `dir` and in any 2-hex bucket subdirectories inside `dir`
/// whose filename ends with `.tmp`.
///
/// Returns the number of orphan `.tmp` files actually removed by this call.
/// Missing directories yield `Ok(0)`.
pub fn clean_orphan_tmp_files(dir: &Path) -> Result<usize, KineticError> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let entries = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };
    let mut removed = 0usize;
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if ft.is_file() && name_str.ends_with(".tmp") {
            if remove_file_if_exists_counted(&entry.path())? {
                removed += 1;
            }
        } else if ft.is_dir() && crate::format::is_two_hex_dir_name(&name_str) {
            removed += clean_orphan_tmp_files_flat(&entry.path())?;
        }
    }
    Ok(removed)
}

/// Remove a file ignoring `NotFound` (idempotent under concurrent cleanup), returning
/// `Ok(true)` if this call actually removed the file and `Ok(false)` if it was already absent.
///
/// On Windows NTFS, concurrent unlinks of the same file can transiently return
/// `ERROR_ACCESS_DENIED` (5, `STATUS_DELETE_PENDING`) or `ERROR_SHARING_VIOLATION` (32);
/// retry briefly and propagate any persistent non-`NotFound` error.
pub fn remove_file_if_exists_counted(path: &Path) -> Result<bool, KineticError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        #[cfg(windows)]
        Err(mut last_err) if is_windows_transient_fs_error(&last_err) => {
            for attempt in 0..20u64 {
                std::thread::sleep(std::time::Duration::from_millis(1 + (attempt % 5)));
                match fs::remove_file(path) {
                    Ok(()) => return Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                    Err(e) if is_windows_transient_fs_error(&e) => {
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

/// Remove a file ignoring `NotFound` (idempotent under concurrent cleanup).
///
/// On Windows NTFS, concurrent unlinks of the same file can transiently return
/// `ERROR_ACCESS_DENIED` (5, `STATUS_DELETE_PENDING`) or `ERROR_SHARING_VIOLATION` (32);
/// retry briefly and propagate any persistent non-`NotFound` error.
pub fn remove_file_if_exists(path: &Path) -> Result<(), KineticError> {
    let _ = remove_file_if_exists_counted(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn fsync_switch_turns_off_only_for_explicit_false_values() {
        for off in ["0", "false", "FALSE", "no", "off", " off "] {
            assert!(
                !fsync_switch_is_on(Some(off)),
                "{off:?} should turn fsync off"
            );
        }
        for on in [
            None,
            Some(""),
            Some("1"),
            Some("true"),
            Some("yes"),
            Some("none"),
        ] {
            assert!(fsync_switch_is_on(on), "{on:?} should keep fsync on");
        }
    }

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
        assert!(!remove_file_if_exists_counted(&missing).unwrap());

        let present = dir.path().join("present.json");
        fs::write(&present, b"ok").unwrap();
        assert!(remove_file_if_exists_counted(&present).unwrap());
        assert!(!remove_file_if_exists_counted(&present).unwrap());

        let subdir = dir.path().join("not-a-file");
        fs::create_dir(&subdir).unwrap();
        assert!(remove_file_if_exists(&subdir).is_err());
    }

    #[test]
    fn read_file_if_exists_retrying_handles_present_missing_and_dir() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("absent.json");
        assert_eq!(read_file_if_exists_retrying(&missing).unwrap(), None);

        let present = dir.path().join("present.json");
        fs::write(&present, b"hello").unwrap();
        assert_eq!(
            read_file_if_exists_retrying(&present).unwrap().as_deref(),
            Some(b"hello".as_slice())
        );

        let subdir = dir.path().join("subdir");
        fs::create_dir(&subdir).unwrap();
        assert!(matches!(
            read_file_if_exists_retrying(&subdir),
            Err(KineticError::Io(_))
        ));
    }

    #[test]
    fn write_content_addressed_heals_truncated_and_corrupt_existing_file() {
        let dir = TempDir::new().unwrap();
        let payload = br#"{"commit_oid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","ok":true}"#;
        let id = sha256_hex(payload);
        let target = dir.path().join(format!("{id}.json"));

        write_content_addressed(dir.path(), &id, "json", payload).unwrap();
        assert_eq!(fs::read(&target).unwrap(), payload);

        // Idempotent rewrite when content already matches.
        write_content_addressed(dir.path(), &id, "json", payload).unwrap();
        assert_eq!(fs::read(&target).unwrap(), payload);

        // Truncated existing file must be healed atomically.
        fs::write(&target, &payload[..5]).unwrap();
        write_content_addressed(dir.path(), &id, "json", payload).unwrap();
        assert_eq!(fs::read(&target).unwrap(), payload);

        // Same-length bitflipped existing file must also be healed atomically.
        let mut flipped = payload.to_vec();
        flipped[10] ^= 0x01;
        assert_ne!(flipped.as_slice(), payload);
        assert_eq!(flipped.len(), payload.len());
        fs::write(&target, &flipped).unwrap();
        write_content_addressed(dir.path(), &id, "json", payload).unwrap();
        assert_eq!(fs::read(&target).unwrap(), payload);

        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn clean_orphan_tmp_files_removes_all_tmp_files_and_skips_dirs() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert_eq!(clean_orphan_tmp_files(&missing).unwrap(), 0);

        let orphan1 = dir.path().join(".state.json.1234.0.tmp");
        let orphan2 = dir.path().join(".abc.tmp");
        let healthy = dir.path().join("abc.json");
        let non_hidden_tmp = dir.path().join("regular.tmp");
        let dot_tmp_dir = dir.path().join(".dir.tmp");

        fs::write(&orphan1, b"partial").unwrap();
        fs::write(&orphan2, b"torn").unwrap();
        fs::write(&healthy, b"{}").unwrap();
        fs::write(&non_hidden_tmp, b"orphan").unwrap();
        fs::create_dir(&dot_tmp_dir).unwrap();

        let removed = clean_orphan_tmp_files(dir.path()).unwrap();
        assert_eq!(removed, 3);
        assert!(!orphan1.exists());
        assert!(!orphan2.exists());
        assert!(!non_hidden_tmp.exists());
        assert!(healthy.is_file());
        assert!(dot_tmp_dir.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn sync_parent_dir_classifies_benign_vs_real_io_errors() {
        let dir = TempDir::new().unwrap();
        assert!(sync_parent_dir(&dir.path().join("state.json")).is_ok());
        assert!(sync_parent_dir(Path::new("bare_filename")).is_ok());

        let missing_parent = dir.path().join("deleted-parent").join("state.json");
        assert!(
            sync_parent_dir(&missing_parent).is_err(),
            "missing/deleted parent directory must propagate as an error"
        );

        #[cfg(target_os = "linux")]
        let benign_errnos: &[i32] = &[9, 22, 30, 95];
        #[cfg(target_os = "macos")]
        let benign_errnos: &[i32] = &[9, 22, 30, 45, 102];
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
        let benign_errnos: &[i32] = &[9, 22, 30];

        for &benign_errno in benign_errnos {
            let err = std::io::Error::from_raw_os_error(benign_errno);
            assert!(
                is_benign_dir_sync_error(&err),
                "errno {benign_errno} must be treated as benign"
            );
        }
        for benign_kind in [
            std::io::ErrorKind::Unsupported,
            std::io::ErrorKind::PermissionDenied,
        ] {
            let err = std::io::Error::new(benign_kind, "benign");
            assert!(is_benign_dir_sync_error(&err));
        }
        assert!(
            !is_benign_dir_sync_error(&std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "deleted parent"
            )),
            "NotFound must not be treated as a benign dir sync error"
        );
        #[cfg(target_os = "linux")]
        assert!(
            !is_benign_dir_sync_error(&std::io::Error::from_raw_os_error(45)),
            "Linux errno 45 (EL2NSYNC) must not be treated as benign"
        );
        #[cfg(target_os = "macos")]
        assert!(
            !is_benign_dir_sync_error(&std::io::Error::from_raw_os_error(95)),
            "macOS errno 95 (EMULTIHOP) must not be treated as benign"
        );
        for real_errno in [2, 5, 28] {
            let err = std::io::Error::from_raw_os_error(real_errno);
            assert!(
                !is_benign_dir_sync_error(&err),
                "real I/O errno {real_errno} must propagate"
            );
        }
    }

    #[test]
    fn write_content_addressed_sharded_creates_bucket_heals_and_rejects_bad_ids() {
        let dir = TempDir::new().unwrap();
        let payload = br#"{"sharded":true,"value":42}"#;
        let id = sha256_hex(payload);

        let path = write_content_addressed_sharded(dir.path(), &id, "json", payload).unwrap();
        assert_eq!(
            path,
            dir.path().join(&id[..2]).join(format!("{}.json", &id[2..]))
        );
        assert_eq!(fs::read(&path).unwrap(), payload);

        // Idempotent rewrite.
        let path2 = write_content_addressed_sharded(dir.path(), &id, "json", payload).unwrap();
        assert_eq!(path2, path);

        // Truncated sharded file is healed atomically.
        fs::write(&path, &payload[..4]).unwrap();
        write_content_addressed_sharded(dir.path(), &id, "json", payload).unwrap();
        assert_eq!(fs::read(&path).unwrap(), payload);

        // Invalid IDs fail closed without writing.
        assert!(matches!(
            write_content_addressed_sharded(dir.path(), "ab", "json", payload),
            Err(KineticError::InvalidFormat(_))
        ));
        assert!(matches!(
            write_content_addressed_sharded(dir.path(), "../escape", "json", payload),
            Err(KineticError::InvalidFormat(_))
        ));
    }

    #[test]
    fn clean_orphan_tmp_files_scans_two_hex_buckets_and_skips_non_hex_dirs() {
        let dir = TempDir::new().unwrap();
        let root_tmp = dir.path().join(".root.1.0.tmp");
        let hex_bucket = dir.path().join("ab");
        let hex_tmp_1 = hex_bucket.join(".cdef.1.0.tmp");
        let hex_tmp_2 = hex_bucket.join("regular.tmp");
        let hex_good = hex_bucket.join("cdef.json");
        let non_hex_dir = dir.path().join("zz");
        let non_hex_tmp = non_hex_dir.join(".keep.tmp");

        fs::create_dir_all(&hex_bucket).unwrap();
        fs::create_dir_all(&non_hex_dir).unwrap();
        fs::write(&root_tmp, b"torn").unwrap();
        fs::write(&hex_tmp_1, b"torn").unwrap();
        fs::write(&hex_tmp_2, b"torn").unwrap();
        fs::write(&hex_good, b"{}").unwrap();
        fs::write(&non_hex_tmp, b"keep").unwrap();

        let removed = clean_orphan_tmp_files(dir.path()).unwrap();
        assert_eq!(removed, 3);
        assert!(!root_tmp.exists());
        assert!(!hex_tmp_1.exists());
        assert!(!hex_tmp_2.exists());
        assert!(hex_good.is_file());
        assert!(non_hex_tmp.is_file());
    }

    #[test]
    fn normalize_windows_symlink_target_strips_verbatim_and_maps_backslashes() {
        assert_eq!(
            normalize_windows_symlink_target(r"..\..\skills"),
            "../../skills"
        );
        assert_eq!(
            normalize_windows_symlink_target(r"\\?\C:\workspace\skills"),
            "C:/workspace/skills"
        );
        assert_eq!(
            normalize_windows_symlink_target("../../skills"),
            "../../skills"
        );
    }
}
