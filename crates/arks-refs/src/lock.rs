//! L0 ref locks (`git-update-ref` pattern).
//!
//! Cite: <https://git-scm.com/docs/git-update-ref>
//! Cite: <https://git-scm.com/docs/api-lockfile>

use crate::RefsError;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Default bounded wait for loose ref `.lock` contention (matches stock Git
/// `core.filesRefLockTimeout` default of 100 ms).
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corefilesRefLockTimeout>
const LOOSE_LOCK_TIMEOUT: Duration = Duration::from_millis(100);

/// Default bounded wait for `packed-refs.lock` contention (bounded subset of
/// stock Git `core.packedRefsTimeout`).
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corepackedRefsTimeout>
const PACKED_LOCK_TIMEOUT: Duration = Duration::from_millis(500);

static LOCK_JITTER: AtomicU64 = AtomicU64::new(0);

/// Path of the exclusive lock sibling for `ref_path`.
pub fn ref_lock_path(ref_path: &Path) -> PathBuf {
    let mut s = ref_path.as_os_str().to_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

fn lock_path(ref_path: &Path) -> PathBuf {
    ref_lock_path(ref_path)
}

/// Exclusive RAII lockfile (`<ref_path>.lock`) created via `O_CREAT | O_EXCL`.
///
/// Uncommitted locks are automatically unlinked on [`Drop`], guaranteeing that
/// failed CAS checks or I/O errors never leak stale `.lock` files.
pub(crate) struct RefLock {
    ref_path: PathBuf,
    lock_path: PathBuf,
    committed: bool,
}

impl RefLock {
    /// Acquire `<ref_path>.lock` exclusively with short bounded retry on
    /// transient `AlreadyExists`.
    pub(crate) fn acquire(ref_path: &Path) -> Result<Self, RefsError> {
        Self::acquire_with_timeout(ref_path, LOOSE_LOCK_TIMEOUT)
    }

    /// Acquire `packed-refs.lock` exclusively with bounded retry on transient
    /// `AlreadyExists`.
    pub(crate) fn acquire_packed(packed_path: &Path) -> Result<Self, RefsError> {
        Self::acquire_with_timeout(packed_path, PACKED_LOCK_TIMEOUT)
    }

    /// Non-blocking exclusive lock acquisition returning `Ok(None)` when already locked.
    pub(crate) fn try_acquire(ref_path: &Path) -> Result<Option<Self>, RefsError> {
        if let Some(parent) = ref_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| RefsError::Io(e.to_string()))?;
        }
        let lock = lock_path(ref_path);
        match OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(_) => Ok(Some(Self {
                ref_path: ref_path.to_path_buf(),
                lock_path: lock,
                committed: false,
            })),
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    || (cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied) =>
            {
                Ok(None)
            }
            Err(e) => Err(RefsError::Io(e.to_string())),
        }
    }

    pub(crate) fn acquire_with_timeout(
        ref_path: &Path,
        timeout: Duration,
    ) -> Result<Self, RefsError> {
        if let Some(parent) = ref_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| RefsError::Io(e.to_string()))?;
        }
        let lock = lock_path(ref_path);
        let deadline = Instant::now() + timeout;
        let mut attempt: u32 = 0;

        loop {
            match OpenOptions::new().write(true).create_new(true).open(&lock) {
                Ok(_) => {
                    return Ok(Self {
                        ref_path: ref_path.to_path_buf(),
                        lock_path: lock,
                        committed: false,
                    });
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::AlreadyExists
                        || (cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied) =>
                {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(RefsError::LockFailed(format!(
                            "{} (ref locked; retry after the holder finishes — exclusive Git lock, no skip)",
                            lock.display()
                        )));
                    }
                    let base_ms = match attempt {
                        0..=2 => 1,
                        3..=5 => 2,
                        6..=9 => 4,
                        _ => 6,
                    };
                    let jitter_ms = LOCK_JITTER.fetch_add(1, Ordering::Relaxed) % 2;
                    let sleep_dur = Duration::from_millis(base_ms + jitter_ms)
                        .min(deadline.saturating_duration_since(now));
                    if !sleep_dur.is_zero() {
                        std::thread::sleep(sleep_dur);
                    }
                    attempt = attempt.saturating_add(1);
                }
                Err(e) => return Err(RefsError::Io(e.to_string())),
            }
        }
    }

    /// Write `payload` into the held lockfile, optionally `sync_all()`, and
    /// atomically rename onto the target ref path.
    pub(crate) fn commit(mut self, payload: &[u8], sync: bool) -> Result<(), RefsError> {
        crate::loose::remove_empty_directories(&self.ref_path);
        if self.ref_path.is_dir() {
            let message = format!("{} is a directory", self.ref_path.display());
            return Err(RefsError::Io(message));
        }
        // Only the lock file is held, not a handle to it: a command that has the locks of many
        // refs would have too many files open.
        let mut f = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&self.lock_path)
            .map_err(|e| RefsError::Io(e.to_string()))?;
        f.write_all(payload)
            .map_err(|e| RefsError::Io(e.to_string()))?;
        if sync {
            f.sync_all().map_err(|e| RefsError::Io(e.to_string()))?;
        }
        drop(f);
        std::fs::rename(&self.lock_path, &self.ref_path)
            .map_err(|e| RefsError::Io(e.to_string()))?;
        self.committed = true;
        Ok(())
    }

    /// Explicitly release and unlink the lockfile without committing.
    pub(crate) fn release(mut self) -> Result<(), RefsError> {
        self.committed = true;
        match std::fs::remove_file(&self.lock_path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(RefsError::Io(e.to_string())),
        }
    }
}

impl Drop for RefLock {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.lock_path);
        }
    }
}

/// Create `ref.lock` exclusively, write `payload`, rename over `ref_path`.
///
/// Durability matches stock Git 2.39 when `core.fsync` is unset: no `fsync`
/// before rename (clean-room strace: `git tag` → 0 fsync; forced `sync_all`
/// was a multi-ms tax on Docker bind mounts and broke G19 short porcelain).
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corefsync>
pub fn write_ref_locked(ref_path: &Path, payload: &[u8]) -> Result<(), RefsError> {
    let lock = RefLock::acquire(ref_path)?;
    lock.commit(payload, false)
}

/// Lock exclusively, delete `ref_path`, remove lock file.
pub fn delete_ref_locked(ref_path: &Path) -> Result<(), RefsError> {
    let lock = RefLock::acquire(ref_path)?;
    match std::fs::remove_file(ref_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(RefsError::Io(e.to_string())),
    }
    lock.release()
}
