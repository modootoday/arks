//! L0 ref locks (`git-update-ref` pattern).
//!
//! Cite: <https://git-scm.com/docs/git-update-ref>
//! Cite: <https://git-scm.com/docs/api-lockfile>

use crate::RefsError;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default bounded wait for loose ref `.lock` contention (100 ms on Unix per stock
/// Git `core.filesRefLockTimeout`; relaxed on Windows to accommodate ~15.6 ms timer ticks).
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corefilesRefLockTimeout>
const LOOSE_LOCK_TIMEOUT: Duration = if cfg!(windows) {
    Duration::from_millis(1000)
} else {
    Duration::from_millis(100)
};

/// Default bounded wait for `packed-refs.lock` contention (bounded subset of
/// stock Git `core.packedRefsTimeout`).
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corepackedRefsTimeout>
const PACKED_LOCK_TIMEOUT: Duration = if cfg!(windows) {
    Duration::from_millis(1500)
} else {
    Duration::from_millis(500)
};

/// Default age after which non-Linux, foreign-host, or PID-less stale locks may be reclaimed.
pub(crate) const STALE_LOCK_AGE: Duration = Duration::from_secs(30);

static LOCK_JITTER: AtomicU64 = AtomicU64::new(0);
static LOCK_SEQ: AtomicU64 = AtomicU64::new(1);

/// Path of the exclusive lock sibling for `ref_path`.
pub fn ref_lock_path(ref_path: &Path) -> PathBuf {
    let mut s = ref_path.as_os_str().to_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

fn lock_path(ref_path: &Path) -> PathBuf {
    ref_lock_path(ref_path)
}

fn reclaim_lock_path(ref_path: &Path) -> PathBuf {
    let mut s = ref_path.as_os_str().to_os_string();
    s.push(".reclaim.lock");
    PathBuf::from(s)
}

fn hidden_temp_lock_path(lock_path: &Path, kind: &str) -> PathBuf {
    let parent = lock_path.parent().unwrap_or_else(|| Path::new("."));
    let seq = LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".reflock.{kind}.{}.{seq}.lock", std::process::id()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn sanitize_host(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_graphic() && *c != '=')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

pub(crate) fn lock_hostname() -> String {
    #[cfg(target_os = "linux")]
    if let Ok(raw) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        let host = sanitize_host(&raw);
        if host != "unknown" {
            return host;
        }
    }
    for var in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(raw) = std::env::var(var) {
            let host = sanitize_host(&raw);
            if host != "unknown" {
                return host;
            }
        }
    }
    if let Ok(raw) = std::fs::read_to_string("/etc/hostname") {
        let host = sanitize_host(&raw);
        if host != "unknown" {
            return host;
        }
    }
    "unknown".to_string()
}

pub(crate) fn parse_lock_meta(
    bytes: &[u8],
) -> (Option<u32>, Option<String>, Option<u64>, Option<u64>) {
    let text = String::from_utf8_lossy(bytes);
    let mut pid = None;
    let mut host = None;
    let mut ts_ms = None;
    let mut token = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("pid=") {
            pid = v.trim().parse::<u32>().ok();
        } else if let Some(v) = line.strip_prefix("host=") {
            let h = v.trim();
            if !h.is_empty() {
                host = Some(h.to_string());
            }
        } else if let Some(v) = line.strip_prefix("ts_ms=") {
            ts_ms = v.trim().parse::<u64>().ok();
        } else if let Some(v) = line.strip_prefix("token=") {
            token = v.trim().parse::<u64>().ok();
        }
    }
    (pid, host, ts_ms, token)
}

#[cfg(target_os = "linux")]
fn is_pid_dead_linux(pid: u32) -> Option<bool> {
    if !Path::new("/proc/self").exists() {
        return None;
    }
    if pid == 0 {
        return Some(true);
    }
    if pid == std::process::id() {
        return Some(false);
    }
    let pdir = PathBuf::from(format!("/proc/{pid}"));
    if !pdir.exists() {
        return Some(true);
    }
    if let Ok(stat) = std::fs::read_to_string(pdir.join("stat"))
        && let Some(rparen) = stat.rfind(')')
    {
        let state = stat[rparen + 1..].trim_start().chars().next();
        if state == Some('Z') {
            return Some(true);
        }
    }
    Some(false)
}

#[cfg(not(target_os = "linux"))]
fn is_pid_dead_linux(_pid: u32) -> Option<bool> {
    None
}

pub(crate) fn is_lock_stale(path: &Path, stale_age: Duration) -> bool {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let (pid_opt, host_opt, ts_opt, _) = parse_lock_meta(&bytes);
    let cur_host = lock_hostname();
    let same_host = match host_opt.as_deref() {
        None | Some("unknown") => true,
        Some(h) => h == cur_host,
    };
    if let Some(pid) = pid_opt
        && same_host
    {
        if pid == std::process::id() {
            return false;
        }
        if let Some(dead) = is_pid_dead_linux(pid) {
            return dead;
        }
    }
    if let Some(ts_ms) = ts_opt {
        return Duration::from_millis(now_ms().saturating_sub(ts_ms)) >= stale_age;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let Ok(age) = SystemTime::now().duration_since(modified) else {
        return false;
    };
    age >= stale_age
}

fn format_lock_payload(token: u64) -> String {
    format!(
        "pid={}\nhost={}\nts_ms={}\ntoken={token}\n",
        std::process::id(),
        lock_hostname(),
        now_ms()
    )
}

fn remove_file_with_retry(path: &Path) -> std::io::Result<()> {
    for attempt in 0..8u32 {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) if e.kind() == ErrorKind::PermissionDenied && attempt < 7 => {
                std::thread::sleep(Duration::from_millis(u64::from(attempt + 1)));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    for attempt in 0..8u32 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::PermissionDenied && attempt < 7 => {
                std::thread::sleep(Duration::from_millis(u64::from(attempt + 1)));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

struct TempRefLockCleanup(Option<PathBuf>);

impl Drop for TempRefLockCleanup {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = remove_file_with_retry(&p);
        }
    }
}

fn create_temp_lock_populated(
    lock_path: &Path,
    payload: &str,
) -> std::io::Result<TempRefLockCleanup> {
    let tmp = hidden_temp_lock_path(lock_path, "tmp");
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    if let Err(e) = f.write_all(payload.as_bytes()).and_then(|()| f.flush()) {
        drop(f);
        let _ = remove_file_with_retry(&tmp);
        return Err(e);
    }
    Ok(TempRefLockCleanup(Some(tmp)))
}

fn link_temp_lock(tmp_path: &Path, lock_path: &Path, payload: &str) -> std::io::Result<()> {
    match std::fs::hard_link(tmp_path, lock_path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::Unsupported => {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(lock_path)?;
            f.write_all(payload.as_bytes())?;
            f.flush()?;
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn try_create_lock_populated(lock_path: &Path, token: u64) -> std::io::Result<()> {
    let payload = format_lock_payload(token);
    let tmp_guard = create_temp_lock_populated(lock_path, &payload)?;
    let tmp_path = tmp_guard.0.as_ref().expect("temp lock path present");
    link_temp_lock(tmp_path, lock_path, &payload)
}

fn is_contended_io_err(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::AlreadyExists
        || (cfg!(windows) && e.kind() == ErrorKind::PermissionDenied)
}

fn reclaim_stale_lock(ref_path: &Path, lock_path: &Path, stale_age: Duration) -> bool {
    let reclaim_path = reclaim_lock_path(ref_path);
    let reclaim_token = LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
    match try_create_lock_populated(&reclaim_path, reclaim_token) {
        Ok(()) => {}
        Err(e) if is_contended_io_err(&e) => {
            if is_lock_stale(&reclaim_path, stale_age) {
                let dead_reclaim = hidden_temp_lock_path(lock_path, "reclaimdead");
                if rename_with_retry(&reclaim_path, &dead_reclaim).is_ok() {
                    let _ = remove_file_with_retry(&dead_reclaim);
                }
            }
            return false;
        }
        Err(_) => return false,
    }

    let mut reclaimed = false;
    if is_lock_stale(lock_path, stale_age) {
        let dead = hidden_temp_lock_path(lock_path, "dead");
        if rename_with_retry(lock_path, &dead).is_ok() {
            if is_lock_stale(&dead, stale_age) {
                let _ = remove_file_with_retry(&dead);
                reclaimed = true;
            } else {
                // Only put it back if somehow observed live right before unlink and lock slot still empty.
                let _ = std::fs::hard_link(&dead, lock_path);
                let _ = remove_file_with_retry(&dead);
            }
        }
    }

    if let Ok(bytes) = std::fs::read(&reclaim_path)
        && parse_lock_meta(&bytes).3 == Some(reclaim_token)
    {
        let _ = remove_file_with_retry(&reclaim_path);
    }
    reclaimed
}

/// Exclusive RAII lockfile (`<ref_path>.lock`) populated via atomic hard-link
/// (`pid`/`host`/`ts_ms`/`token`) with verified dead-PID reclamation and
/// token-checked unlink on [`Drop`].
pub(crate) struct RefLock {
    ref_path: PathBuf,
    lock_path: PathBuf,
    token: u64,
    committed: bool,
}

impl RefLock {
    /// Acquire `<ref_path>.lock` exclusively with short bounded retry on
    /// transient `AlreadyExists`.
    pub(crate) fn acquire(ref_path: &Path) -> Result<Self, RefsError> {
        Self::acquire_with_timeout(ref_path, LOOSE_LOCK_TIMEOUT)
    }

    /// Acquire `packed-refs.lock` / `tables.list.lock` exclusively with bounded retry.
    pub(crate) fn acquire_packed(packed_path: &Path) -> Result<Self, RefsError> {
        Self::acquire_with_timeout(packed_path, PACKED_LOCK_TIMEOUT)
    }

    /// Non-blocking exclusive lock acquisition returning `Ok(None)` when already locked.
    pub(crate) fn try_acquire(ref_path: &Path) -> Result<Option<Self>, RefsError> {
        if let Some(parent) = ref_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| RefsError::Io(e.to_string()))?;
        }
        let lock = lock_path(ref_path);
        let token = LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
        match try_create_lock_populated(&lock, token) {
            Ok(()) => Ok(Some(Self {
                ref_path: ref_path.to_path_buf(),
                lock_path: lock,
                token,
                committed: false,
            })),
            Err(e) if is_contended_io_err(&e) => {
                if is_lock_stale(&lock, STALE_LOCK_AGE) {
                    reclaim_stale_lock(ref_path, &lock, STALE_LOCK_AGE);
                    let retry_token = LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
                    match try_create_lock_populated(&lock, retry_token) {
                        Ok(()) => Ok(Some(Self {
                            ref_path: ref_path.to_path_buf(),
                            lock_path: lock,
                            token: retry_token,
                            committed: false,
                        })),
                        Err(e2) if is_contended_io_err(&e2) => Ok(None),
                        Err(e2) => Err(RefsError::Io(e2.to_string())),
                    }
                } else {
                    Ok(None)
                }
            }
            Err(e) => Err(RefsError::Io(e.to_string())),
        }
    }

    pub(crate) fn acquire_with_timeout(
        ref_path: &Path,
        timeout: Duration,
    ) -> Result<Self, RefsError> {
        Self::acquire_with_timeout_and_stale(ref_path, timeout, STALE_LOCK_AGE)
    }

    pub(crate) fn acquire_with_timeout_and_stale(
        ref_path: &Path,
        timeout: Duration,
        stale_age: Duration,
    ) -> Result<Self, RefsError> {
        if let Some(parent) = ref_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| RefsError::Io(e.to_string()))?;
        }
        let lock = lock_path(ref_path);
        let token = LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
        let payload = format_lock_payload(token);
        let tmp_guard = create_temp_lock_populated(&lock, &payload)
            .map_err(|e| RefsError::Io(e.to_string()))?;
        let deadline = Instant::now() + timeout;
        let mut attempt: u32 = 0;

        loop {
            let tmp_path = tmp_guard.0.as_ref().expect("temp lock path present");
            match link_temp_lock(tmp_path, &lock, &payload) {
                Ok(()) => {
                    drop(tmp_guard);
                    return Ok(Self {
                        ref_path: ref_path.to_path_buf(),
                        lock_path: lock,
                        token,
                        committed: false,
                    });
                }
                Err(e) if is_contended_io_err(&e) => {
                    if attempt.trailing_zeros() >= 2
                        && is_lock_stale(&lock, stale_age)
                        && reclaim_stale_lock(ref_path, &lock, stale_age)
                    {
                        attempt = attempt.saturating_add(1);
                        if Instant::now() < deadline {
                            continue;
                        }
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(RefsError::LockFailed(format!(
                            "{} (ref locked; retry after the holder finishes — exclusive Git lock, no skip)",
                            lock.display()
                        )));
                    }
                    if attempt == 0 {
                        std::thread::yield_now();
                    } else {
                        let base_ms = match attempt {
                            1 | 2 => 1,
                            3 | 4 => 2,
                            5..=7 => 4,
                            8..=10 => 8,
                            _ => 12,
                        };
                        let jitter_ms = LOCK_JITTER.fetch_add(1, Ordering::Relaxed) % 3;
                        let sleep_dur = Duration::from_millis(base_ms + jitter_ms)
                            .min(deadline.saturating_duration_since(now));
                        if !sleep_dur.is_zero() {
                            std::thread::sleep(sleep_dur);
                        }
                    }
                    attempt = attempt.saturating_add(1);
                }
                Err(e) => return Err(RefsError::Io(e.to_string())),
            }
        }
    }

    fn verify_owned(&self) -> bool {
        let Ok(bytes) = std::fs::read(&self.lock_path) else {
            return false;
        };
        parse_lock_meta(&bytes).3 == Some(self.token)
    }

    /// Write clean `payload` into the held lockfile, optionally `sync_all()`, and
    /// atomically rename onto the target ref path.
    pub(crate) fn commit(mut self, payload: &[u8], sync: bool) -> Result<(), RefsError> {
        if !self.verify_owned() {
            self.committed = true;
            return Err(RefsError::LockFailed(format!(
                "{} (ref lock ownership lost before commit)",
                self.lock_path.display()
            )));
        }
        crate::loose::remove_empty_directories(&self.ref_path);
        if self.ref_path.is_dir() {
            let message = format!("{} is a directory", self.ref_path.display());
            return Err(RefsError::Io(message));
        }
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.lock_path)
            .map_err(|e| RefsError::Io(e.to_string()))?;
        f.seek(SeekFrom::Start(0))
            .map_err(|e| RefsError::Io(e.to_string()))?;
        f.set_len(0).map_err(|e| RefsError::Io(e.to_string()))?;
        f.write_all(payload)
            .map_err(|e| RefsError::Io(e.to_string()))?;
        f.flush().map_err(|e| RefsError::Io(e.to_string()))?;
        if sync {
            f.sync_all().map_err(|e| RefsError::Io(e.to_string()))?;
        }
        drop(f);
        rename_with_retry(&self.lock_path, &self.ref_path).map_err(|e| {
            // The file no longer holds the token, so `drop` would leave it.
            let _ = remove_file_with_retry(&self.lock_path);
            RefsError::Io(e.to_string())
        })?;
        self.committed = true;
        Ok(())
    }

    /// Explicitly release and unlink the lockfile without committing.
    pub(crate) fn release(mut self) -> Result<(), RefsError> {
        self.committed = true;
        if !self.verify_owned() {
            return Ok(());
        }
        remove_file_with_retry(&self.lock_path).map_err(|e| RefsError::Io(e.to_string()))
    }
}

impl Drop for RefLock {
    fn drop(&mut self) {
        if !self.committed && self.verify_owned() {
            let _ = remove_file_with_retry(&self.lock_path);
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
    remove_file_with_retry(ref_path).map_err(|e| RefsError::Io(e.to_string()))?;
    lock.release()
}
