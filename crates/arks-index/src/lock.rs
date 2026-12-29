//! L0 index lock (`index.lock` → `index`).
//!
//! Cite: <https://git-scm.com/docs/api-lockfile>
//! Cite: <https://git-scm.com/docs/gitformat-index>

use crate::error::IndexError;
use crate::seen::{end_first, refuse_changed, start_again};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread::ThreadId;
use std::time::Duration;

/// The locks that this process has made. Whoever makes, renames or removes one of them does so
/// with the list in hand, so [`remove_index_locks`] never meets the lock of another process.
static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());

struct Held {
    lock: PathBuf,
    /// Threads of one process keep each other out as processes do.
    thread: ThreadId,
    /// It stays when the index is written, and goes with its guard.
    stays: bool,
}

impl Held {
    fn is(&self, lock: &Path) -> bool {
        self.lock == lock && self.thread == std::thread::current().id()
    }
}

/// Other files that go when this process ends by a signal.
static ALSO: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// What this process does before it makes its first lock.
static BEFORE: OnceLock<fn()> = OnceLock::new();

static INDEX_LOCK_CREATIONS: AtomicU64 = AtomicU64::new(0);

/// Number of `index.lock` exclusive creations performed by this process.
pub fn index_lock_creations() -> u64 {
    INDEX_LOCK_CREATIONS.load(Ordering::Relaxed)
}

/// Let `prepare` run before each lock that this process makes. A program names what takes its
/// locks away when it ends early.
pub fn before_index_lock(prepare: fn()) {
    let _ = BEFORE.set(prepare);
}

/// Path of the exclusive lock sibling for `index_path` (`index` → `index.lock`).
pub fn index_lock_path(index_path: &Path) -> PathBuf {
    let mut s = index_path.as_os_str().to_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

fn held() -> MutexGuard<'static, Vec<Held>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

/// Make the lock file, or find it among our own. Returns whether it was made.
fn take(lock: PathBuf, stays: bool) -> Result<bool, IndexError> {
    if let Some(prepare) = BEFORE.get() {
        prepare();
    }
    let mut held = held();
    if held.iter().any(|h| h.is(&lock)) {
        return Ok(false);
    }
    if let Some(parent) = lock.parent() {
        fs::create_dir_all(parent).map_err(|e| IndexError::Io(e.to_string()))?;
    }
    // Exclusive creation (`O_CREAT|O_EXCL`): a lock that is there is never skipped.
    let made = OpenOptions::new().write(true).create_new(true).open(&lock);
    made.map_err(|e| {
        let lock = lock.display().to_string();
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            return IndexError::LockFailed(lock);
        }
        let why = e.to_string();
        let why = why.split(" (os error").next().unwrap_or(&why).to_string();
        IndexError::LockNotMade { lock, why }
    })?;
    INDEX_LOCK_CREATIONS.fetch_add(1, Ordering::Relaxed);
    let thread = std::thread::current().id();
    held.push(Held {
        lock,
        thread,
        stays,
    });
    Ok(true)
}

/// Where the next index is written while the lock stays.
fn beside(lock: &Path) -> PathBuf {
    lock.with_extension("lock-next")
}

/// End our lock: with `index` it becomes the index, else it goes. `false` when it had ended.
fn end(lock: &Path, index: Option<&Path>) -> std::io::Result<bool> {
    let mut held = held();
    let Some(i) = held.iter().position(|h| h.is(lock)) else {
        return Ok(false);
    };
    held.swap_remove(i);
    let renamed = index.map_or(Ok(()), |index| fs::rename(lock, index));
    if index.is_none() || renamed.is_err() {
        let _ = fs::remove_file(lock);
    }
    renamed.map(|()| true)
}

/// `index.lock`, held while a command reads the index, does its work and writes the index.
///
/// Of [`hold_index_lock`], the next write of this index ends the lock; of [`keep_index_lock`], it
/// stays for more than one write. In both cases it goes with the guard.
#[must_use = "the lock is released when the guard is dropped"]
pub struct IndexLockGuard {
    /// `None` when this process had the lock already: the first guard ends it.
    lock: Option<PathBuf>,
}

impl IndexLockGuard {
    /// The lock file; `None` when an earlier guard of this process has it.
    pub fn path(&self) -> Option<&Path> {
        self.lock.as_deref()
    }

    /// Put the new index into the lock file and keep the lock. The file is looked up by its name:
    /// a hook that is told to use it as its index puts another one in its place.
    pub fn fill(&self, bytes: &[u8]) -> Result<(), IndexError> {
        let lock = self.path().ok_or_else(|| gone("held elsewhere"))?;
        let held = held();
        if !held.iter().any(|h| h.is(lock)) {
            return Err(gone("ended already"));
        }
        fs::write(lock, bytes).map_err(|e| IndexError::Io(e.to_string()))
    }

    /// What is in the lock file becomes the index.
    pub fn finish(self) -> Result<(), IndexError> {
        let lock = self.path().ok_or_else(|| gone("held elsewhere"))?;
        let index = lock.with_extension("");
        if !end(lock, Some(&index)).map_err(|e| IndexError::Io(e.to_string()))? {
            return Err(gone("ended already"));
        }
        Ok(())
    }
}

fn gone(why: &str) -> IndexError {
    IndexError::Io(format!("lock of the index: {why}"))
}

impl Drop for IndexLockGuard {
    fn drop(&mut self) {
        if let Some(lock) = &self.lock {
            let _ = end(lock, None);
            end_first(&lock.with_extension(""));
        }
    }
}

/// Take `index.lock` before the index is read. Two writers can then not start from the same index
/// and drop each other's changes. A lock of another process is an error at once. What this thread
/// has read of the index before does not count any more: read it again.
/// Cite: <https://git-scm.com/docs/api-lockfile>
pub fn hold_index_lock(index_path: &Path) -> Result<IndexLockGuard, IndexError> {
    guard(index_path, false)
}

/// [`hold_index_lock`] for a command that writes the index more than once: nobody else has a turn
/// before the guard goes.
pub fn keep_index_lock(index_path: &Path) -> Result<IndexLockGuard, IndexError> {
    guard(index_path, true)
}

fn guard(index_path: &Path, stays: bool) -> Result<IndexLockGuard, IndexError> {
    let lock = index_lock_path(index_path);
    let made = take(lock.clone(), stays)?;
    if made {
        start_again(index_path);
    }
    Ok(IndexLockGuard {
        lock: made.then_some(lock),
    })
}

/// [`hold_index_lock`] for a command that goes on with what it has read before: an error when
/// another process has changed the index since.
pub fn hold_index_lock_as_read(index_path: &Path) -> Result<IndexLockGuard, IndexError> {
    let lock = index_lock_path(index_path);
    let made = take(lock.clone(), false)?;
    let guard = IndexLockGuard {
        lock: made.then_some(lock),
    };
    if made {
        refuse_changed(index_path)?;
    }
    Ok(guard)
}

/// [`keep_index_lock`] for a command that has read the index with
/// [`crate::Index::read_path_first`] and goes on with that.
pub fn keep_index_lock_after_reading(index_path: &Path) -> Result<IndexLockGuard, IndexError> {
    let lock = index_lock_path(index_path);
    let made = take(lock.clone(), true).inspect_err(|_| end_first(index_path))?;
    Ok(IndexLockGuard {
        lock: made.then_some(lock),
    })
}

/// Whether this thread has the lock of this index: then nobody else has changed it.
pub(crate) fn is_ours(index_path: &Path) -> bool {
    let lock = index_lock_path(index_path);
    held().iter().any(|h| h.is(&lock))
}

/// Whether another process, or another thread, has the lock of this index.
pub fn index_locked_by_another(index_path: &Path) -> bool {
    let lock = index_lock_path(index_path);
    !held().iter().any(|h| h.is(&lock)) && lock.exists()
}

/// Name another file of this process that [`remove_index_locks`] removes.
pub fn remove_with_index_locks(path: PathBuf) {
    ALSO.lock().unwrap_or_else(|e| e.into_inner()).push(path);
}

/// Remove every lock of this process, which is about to end, and make no other one.
pub fn remove_index_locks() {
    // Whoever has the list may be the thread that has failed: do not wait for ever.
    for _ in 0..200 {
        if let Ok(mut held) = HELD.try_lock() {
            for Held { lock, stays, .. } in held.drain(..) {
                if stays {
                    let _ = fs::remove_file(beside(&lock));
                }
                let _ = fs::remove_file(lock);
            }
            for path in ALSO.try_lock().iter().flat_map(|also| also.iter()) {
                let _ = fs::remove_file(path);
            }
            std::mem::forget(held);
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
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
///
/// A lock that this process holds already ([`hold_index_lock`]) is used, and ended.
pub fn update_index_locked(
    index_path: &Path,
    make: impl FnOnce() -> Result<Option<Vec<u8>>, IndexError>,
) -> Result<bool, IndexError> {
    replace_index(index_path, |file| match make()? {
        Some(bytes) => fs::write(file, bytes)
            .map(|()| true)
            .map_err(|e| IndexError::Io(e.to_string())),
        None => Ok(false),
    })
}

/// [`update_index_locked`] with a `make` that writes the file itself, and says whether it did.
pub(crate) fn replace_index(
    index_path: &Path,
    make: impl FnOnce(&Path) -> Result<bool, IndexError>,
) -> Result<bool, IndexError> {
    let io = |e: std::io::Error| IndexError::Io(e.to_string());
    let lock = index_lock_path(index_path);
    take(lock.clone(), false)?;
    if !held().iter().any(|h| h.is(&lock) && h.stays) {
        let written = make(&lock);
        let ended = end(&lock, matches!(written, Ok(true)).then_some(index_path));
        return written.and_then(|written| ended.map(|_| written).map_err(io));
    }
    let next = beside(&lock);
    let written = make(&next).and_then(|written| match written {
        true => fs::rename(&next, index_path).map(|()| true).map_err(io),
        false => Ok(false),
    });
    if written.is_err() {
        let _ = fs::remove_file(&next);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_lock_ends_with_the_first_write_or_with_its_guard() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index");
        let lock = index_lock_path(&index);
        let first = hold_index_lock(&index).unwrap();
        // The same process may ask again; only the first guard ends the lock.
        drop(hold_index_lock(&index).unwrap());
        assert!(lock.exists());
        assert!(!index_locked_by_another(&index));
        write_index_locked(&index, b"one").unwrap();
        assert!(!lock.exists());
        // After the write the lock may belong to another process.
        fs::write(&lock, b"").unwrap();
        drop(first);
        assert!(lock.exists(), "the lock of another process stays");
        assert!(index_locked_by_another(&index));
        assert!(matches!(
            hold_index_lock(&index),
            Err(IndexError::LockFailed(_))
        ));
        assert!(write_index_locked(&index, b"two").is_err());
        assert_eq!(fs::read(&index).unwrap(), b"one");
        fs::remove_file(&lock).unwrap();
        drop(hold_index_lock(&index).unwrap());
        assert!(!lock.exists());
    }

    #[test]
    fn a_filled_lock_is_the_index_at_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index");
        let guard = hold_index_lock(&index).unwrap();
        let lock = guard.path().unwrap().to_path_buf();
        guard.fill(b"first, longer").unwrap();
        guard.fill(b"second").unwrap();
        assert_eq!(fs::read(&lock).unwrap(), b"second");
        // A hook has the lock file as its index: written under a lock of its own.
        write_index_locked(&lock, b"hook").unwrap();
        assert!(!index_lock_path(&lock).exists() && !index.exists());
        assert!(hold_index_lock(&index).unwrap().path().is_none());
        guard.finish().unwrap();
        assert_eq!(fs::read(&index).unwrap(), b"hook");
        assert!(!lock.exists());

        let guard = hold_index_lock(&index).unwrap();
        fs::remove_file(&lock).unwrap();
        assert!(guard.finish().is_err());
        let guard = hold_index_lock(&index).unwrap();
        guard.fill(b"given up").unwrap();
        drop(guard);
        assert!(!lock.exists());
        assert_eq!(fs::read(&index).unwrap(), b"hook");
    }

    #[test]
    fn a_write_that_fails_removes_the_held_lock() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index");
        let _lock = hold_index_lock(&index).unwrap();
        let failed = update_index_locked(&index, || Err(IndexError::Io("no".into())));
        assert!(failed.is_err());
        assert!(!index_lock_path(&index).exists() && !index.exists());
    }

    #[test]
    fn a_kept_lock_stays_when_the_index_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index");
        let lock = index_lock_path(&index);
        let kept = keep_index_lock(&index).unwrap();
        for bytes in [b"one", b"two"] {
            write_index_locked(&index, bytes).unwrap();
            assert_eq!(fs::read(&index).unwrap(), bytes);
            assert!(lock.exists() && !beside(&lock).exists());
        }
        assert!(update_index_locked(&index, || Err(IndexError::Io("no".into()))).is_err());
        assert!(!update_index_locked(&index, || Ok(None)).unwrap());
        assert!(lock.exists());
        // Another thread is another writer.
        std::thread::scope(|s| {
            let other = s.spawn(|| hold_index_lock(&index).map(drop)).join();
            assert!(matches!(other.unwrap(), Err(IndexError::LockFailed(_))));
        });
        drop(kept);
        assert!(!lock.exists());
        assert_eq!(fs::read(&index).unwrap(), b"two");
    }
}
