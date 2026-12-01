//! L2 durable lease state under `$GIT_DIR/arks/leases/`.

use crate::error::LeaseError;
use crate::manager::LeaseManager;
use crate::types::{LeaseRecord, ResourceId, now_ms};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static LOCK_JITTER: AtomicU64 = AtomicU64::new(0);

/// Maximum age before an abandoned lease `.lock` file is treated as stale and reclaimed.
pub(crate) const STALE_LOCK_AGE: Duration = Duration::from_secs(30);

/// Bounded wait duration for contending lease store writers.
/// Sized to accommodate high-contention bursts (e.g. 32+ concurrent durable
/// `fsync` writers on Windows NTFS where default timer granularity is ~15.6ms).
pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// Sibling `.lock` path for a durable lease file.
pub(crate) fn lock_path_for(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

fn reclaim_lock_path_for(lock_path: &Path) -> PathBuf {
    let mut s = lock_path.as_os_str().to_os_string();
    s.push(".reclaim");
    PathBuf::from(s)
}

fn is_lock_stale(path: &Path, stale_age: Duration) -> bool {
    let Ok(meta) = fs::metadata(path) else {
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

/// Exclusive `O_CREAT | O_EXCL` lockfile guard with bounded retry/backoff and
/// stale-lock reclamation for multi-process / multi-thread lease RMW cycles.
#[derive(Debug)]
pub(crate) struct FileLockGuard {
    lock_path: PathBuf,
}

impl FileLockGuard {
    pub(crate) fn acquire(target: &Path) -> Result<Self, LeaseError> {
        Self::acquire_with(target, LOCK_TIMEOUT, STALE_LOCK_AGE)
    }

    pub(crate) fn acquire_with(
        target: &Path,
        timeout: Duration,
        stale_age: Duration,
    ) -> Result<Self, LeaseError> {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| LeaseError::Io(e.to_string()))?;
        }
        let lock_path = lock_path_for(target);
        let reclaim_path = reclaim_lock_path_for(&lock_path);
        let deadline = Instant::now() + timeout;
        let mut attempt: u32 = 0;

        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut f) => {
                    let _ = writeln!(f, "pid={}", std::process::id());
                    drop(f);
                    return Ok(Self { lock_path });
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::AlreadyExists
                        || (cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied) =>
                {
                    if e.kind() == std::io::ErrorKind::AlreadyExists
                        && is_lock_stale(&lock_path, stale_age)
                    {
                        if OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&reclaim_path)
                            .is_ok()
                        {
                            // Re-verify staleness under reclaim lock so two reclaimers
                            // never unlink a newly created live lockfile.
                            if is_lock_stale(&lock_path, stale_age) {
                                let _ = remove_file_with_retry(&lock_path);
                            }
                            let _ = remove_file_with_retry(&reclaim_path);
                            continue;
                        }
                        if is_lock_stale(&reclaim_path, stale_age) {
                            let _ = remove_file_with_retry(&reclaim_path);
                        }
                    }

                    let now = Instant::now();
                    if now >= deadline {
                        return Err(LeaseError::Io(format!(
                            "timed out acquiring lease lock {}",
                            lock_path.display()
                        )));
                    }
                    if attempt < 4 {
                        std::thread::yield_now();
                    } else {
                        let base_ms = match attempt {
                            4..=7 => 1,
                            8..=13 => 2,
                            14..=20 => 5,
                            _ => 10,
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
                Err(e) => {
                    return Err(LeaseError::Io(format!(
                        "acquire lease lock {}: {e}",
                        lock_path.display()
                    )));
                }
            }
        }
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = remove_file_with_retry(&self.lock_path);
    }
}

pub(crate) fn remove_file_with_retry(path: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..16u32 {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 15 => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(2 * u64::from((attempt + 1).min(8))));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("remove failed")))
}

fn unique_tmp_path(target: &Path) -> PathBuf {
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("durable.json");
    target.with_file_name(format!(".{name}.{pid}.{seq}.tmp"))
}

pub(crate) fn atomic_rename_with_retry(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..16u32 {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 15 => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(5 * u64::from((attempt + 1).min(10))));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

pub(crate) fn read_file_with_retry(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut last_err = None;
    for attempt in 0..16u32 {
        match fs::read(path) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 15 => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(5 * u64::from((attempt + 1).min(10))));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("read failed")))
}

/// Canonical relative durable lease path (stock Git ignores unknown `.git` subtrees).
pub const LEASES_REL: &str = "arks/leases/durable.json";

/// Legacy GA `v1.x` durable lease path retained strictly for read-fallback compatibility.
pub const LEGACY_V1_LEASES_REL: &str = "arks/leases/leases.json";

/// Canonical leases directory under `git_dir` (`<git_dir>/arks/leases`).
///
/// Uses chained `.join(...)` segments instead of a slash-delimited string so
/// Win32 `\\?\` verbatim paths resolve cleanly on Windows.
pub fn leases_dir(git_dir: &Path) -> PathBuf {
    git_dir.join("arks").join("leases")
}

/// Canonical durable lease file path (`<git_dir>/arks/leases/durable.json`).
pub fn durable_leases_path(git_dir: &Path) -> PathBuf {
    leases_dir(git_dir).join("durable.json")
}

/// Legacy GA `v1.x` durable lease file path (`<git_dir>/arks/leases/leases.json`).
pub fn legacy_v1_leases_path(git_dir: &Path) -> PathBuf {
    leases_dir(git_dir).join("leases.json")
}

/// On-disk lease table for L2 (durable across arks processes).
#[derive(Debug)]
pub struct DurableLeaseStore {
    path: PathBuf,
    legacy_path: PathBuf,
    manager: LeaseManager,
    baseline: Mutex<BTreeMap<ResourceId, LeaseRecord>>,
}

impl DurableLeaseStore {
    /// Open or create the durable store under `git_dir`.
    pub fn open(git_dir: impl AsRef<Path>) -> Result<Self, LeaseError> {
        let git_dir = git_dir.as_ref();
        let path = durable_leases_path(git_dir);
        let legacy_path = legacy_v1_leases_path(git_dir);
        let mut store = Self {
            path,
            legacy_path,
            manager: LeaseManager::new(),
            baseline: Mutex::new(BTreeMap::new()),
        };
        store.reload()?;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn manager(&self) -> &LeaseManager {
        &self.manager
    }

    pub fn manager_mut(&mut self) -> &mut LeaseManager {
        &mut self.manager
    }

    fn read_records_unlocked(&self) -> Result<Vec<LeaseRecord>, LeaseError> {
        // Prefer canonical `arks/leases/durable.json`; fall back to GA `v1.x`
        // `arks/leases/leases.json` strictly when the canonical file does not exist.
        let bytes_opt =
            match read_file_with_retry(&self.path).map_err(|e| LeaseError::Io(e.to_string()))? {
                Some(bytes) => Some(bytes),
                None => read_file_with_retry(&self.legacy_path)
                    .map_err(|e| LeaseError::Io(e.to_string()))?,
            };
        let Some(bytes) = bytes_opt else {
            return Ok(Vec::new());
        };
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_slice(&bytes).map_err(|e| LeaseError::Corrupt(e.to_string()))
    }

    fn write_records_unlocked(&self, records: &[LeaseRecord]) -> Result<(), LeaseError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| LeaseError::Io(e.to_string()))?;
        }
        let bytes =
            serde_json::to_vec_pretty(records).map_err(|e| LeaseError::Corrupt(e.to_string()))?;
        let tmp = unique_tmp_path(&self.path);
        let write_res = (|| -> std::io::Result<()> {
            let mut f = File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(LeaseError::Io(e.to_string()));
        }
        if let Err(e) = atomic_rename_with_retry(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(LeaseError::Io(e.to_string()));
        }
        Ok(())
    }

    fn set_baseline(&self, records: &[LeaseRecord]) -> Result<(), LeaseError> {
        let mut base = self
            .baseline
            .lock()
            .map_err(|_| LeaseError::Io("lease baseline mutex poisoned".into()))?;
        base.clear();
        for rec in records {
            base.insert(rec.resource_id.clone(), rec.clone());
        }
        Ok(())
    }

    /// Load from disk (missing file = empty table).
    pub fn reload(&mut self) -> Result<(), LeaseError> {
        let records = self.read_records_unlocked()?;
        self.set_baseline(&records)?;
        self.manager.replace_all(records);
        Ok(())
    }

    /// Execute an atomic read-modify-write transaction under the exclusive
    /// `<durable.json>.lock` file, persisting the result before releasing the lock.
    pub fn update_locked<T, F>(&mut self, f: F) -> Result<T, LeaseError>
    where
        F: FnOnce(&mut LeaseManager) -> Result<T, LeaseError>,
    {
        let _lock = FileLockGuard::acquire(&self.path)?;
        let disk_records = self.read_records_unlocked()?;
        self.manager.replace_all(disk_records);
        let out = f(&mut self.manager)?;
        let updated = self.manager.snapshot();
        self.write_records_unlocked(&updated)?;
        self.set_baseline(&updated)?;
        Ok(out)
    }

    /// Atomically acquire or renew a durable lease under the lockfile.
    pub fn grant(
        &mut self,
        resource_id: impl Into<ResourceId>,
        holder: impl Into<String>,
        ttl: Duration,
    ) -> Result<LeaseRecord, LeaseError> {
        self.update_locked(|m| m.grant(resource_id, holder, ttl))
    }

    /// Atomically acquire or renew a durable lease at explicit `now` under the lockfile.
    pub fn grant_at(
        &mut self,
        resource_id: impl Into<ResourceId>,
        holder: impl Into<String>,
        ttl: Duration,
        now: u64,
    ) -> Result<LeaseRecord, LeaseError> {
        self.update_locked(|m| m.grant_at(resource_id, holder, ttl, now))
    }

    /// Atomically release a durable lease held by `holder` under the lockfile.
    pub fn release(
        &mut self,
        resource_id: impl AsRef<str>,
        holder: impl AsRef<str>,
    ) -> Result<(), LeaseError> {
        self.update_locked(|m| m.release(resource_id, holder))
    }

    /// Atomically expire due leases under the lockfile.
    pub fn expire_due(&mut self) -> Result<Vec<LeaseRecord>, LeaseError> {
        self.update_locked(|m| Ok(m.expire_due()))
    }

    /// Atomically expire due leases at explicit `now` under the lockfile.
    pub fn expire_due_at(&mut self, now: u64) -> Result<Vec<LeaseRecord>, LeaseError> {
        self.update_locked(|m| Ok(m.expire_due_at(now)))
    }

    /// Persist current manager changes atomically under `<durable.json>.lock`.
    ///
    /// Re-reads the on-disk table under lock and applies only this handle's
    /// delta relative to its last loaded/saved baseline, enforcing mutual
    /// exclusion against concurrent writers and preventing lost updates.
    pub fn save(&self) -> Result<(), LeaseError> {
        let _lock = FileLockGuard::acquire(&self.path)?;
        let mut disk_map: BTreeMap<ResourceId, LeaseRecord> = self
            .read_records_unlocked()?
            .into_iter()
            .map(|r| (r.resource_id.clone(), r))
            .collect();

        let desired_list = self.manager.snapshot();
        let desired: BTreeMap<ResourceId, LeaseRecord> = desired_list
            .iter()
            .map(|r| (r.resource_id.clone(), r.clone()))
            .collect();

        let mut base = self
            .baseline
            .lock()
            .map_err(|_| LeaseError::Io("lease baseline mutex poisoned".into()))?;

        // Apply removals that occurred relative to this handle's baseline without
        // deleting a brand-new lease granted concurrently to a different holder.
        for (k, base_rec) in base.iter() {
            if !desired.contains_key(k) {
                if let Some(disk_rec) = disk_map.get(k) {
                    if disk_rec.holder == base_rec.holder {
                        disk_map.remove(k);
                    }
                }
            }
        }

        // Apply additions/updates relative to baseline, enforcing mutual exclusion
        // against any conflicting live holder written concurrently to disk.
        let wall_now = now_ms();
        for (k, new_rec) in &desired {
            if base.get(k) == Some(new_rec) {
                continue;
            }
            if let Some(disk_rec) = disk_map.get(k) {
                if disk_rec.holder != new_rec.holder {
                    let expired_on_wall_clock =
                        disk_rec.is_expired_at(wall_now) && !new_rec.is_expired_at(wall_now);
                    if !expired_on_wall_clock {
                        return Err(LeaseError::AlreadyHeld {
                            resource_id: k.clone(),
                            holder: disk_rec.holder.clone(),
                        });
                    }
                }
            }
            disk_map.insert(k.clone(), new_rec.clone());
        }

        let merged: Vec<LeaseRecord> = disk_map.into_values().collect();
        self.write_records_unlocked(&merged)?;
        *base = desired;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn durable_lease_32_threads_concurrent_save_no_corruption_or_tmp_leak() {
        let dir = TempDir::new().unwrap();
        let root = Arc::new(dir.path().to_path_buf());

        let mut handles = Vec::new();
        for tid in 0..32u32 {
            let d = Arc::clone(&root);
            handles.push(std::thread::spawn(move || {
                for iter in 0..8u32 {
                    let mut store = DurableLeaseStore::open(d.as_path()).unwrap();
                    let _ = store.manager_mut().grant_at(
                        format!("refs/heads/agent-{tid}-{iter}"),
                        format!("agent-{tid}"),
                        Duration::from_secs(60),
                        1_700_000_000_000 + u64::from(tid) * 100 + u64::from(iter),
                    );
                    store.save().unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        // Final file must parse cleanly as valid JSON with ALL 256 leases preserved
        // and zero leftover .tmp or .lock files.
        let final_store = DurableLeaseStore::open(root.as_path()).unwrap();
        assert_eq!(
            final_store.manager().snapshot().len(),
            32 * 8,
            "zero lost updates across 32 concurrent writers"
        );
        let leases_root = leases_dir(root.as_path());
        let leftovers: Vec<_> = fs::read_dir(&leases_root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                name.ends_with(".tmp") || name.ends_with(".lock")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover tmp/lock files: {leftovers:?}"
        );
    }

    #[test]
    fn durable_lease_multithread_mutual_exclusion_single_winner() {
        let dir = TempDir::new().unwrap();
        let root = Arc::new(dir.path().to_path_buf());
        let threads = 16usize;
        let barrier = Arc::new(Barrier::new(threads));

        // Direct locked RMW `grant` mutual exclusion: exactly 1 winner out of 16.
        let mut handles = Vec::with_capacity(threads);
        for tid in 0..threads {
            let d = Arc::clone(&root);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let mut store = DurableLeaseStore::open(d.as_path()).unwrap();
                b.wait();
                store.grant(
                    "refns:refs/heads/main",
                    format!("worker-{tid}"),
                    Duration::from_secs(60),
                )
            }));
        }
        let mut winners = Vec::new();
        let mut rejected = 0usize;
        for h in handles {
            match h.join().unwrap() {
                Ok(rec) => winners.push(rec.holder),
                Err(LeaseError::AlreadyHeld { .. }) => rejected += 1,
                Err(e) => panic!("unexpected lease error: {e:?}"),
            }
        }
        assert_eq!(
            winners.len(),
            1,
            "expected exactly 1 lease winner: {winners:?}"
        );
        assert_eq!(rejected, threads - 1);

        let verify = DurableLeaseStore::open(root.as_path()).unwrap();
        assert_eq!(
            verify
                .manager()
                .inspect("refns:refs/heads/main")
                .unwrap()
                .holder,
            winners[0]
        );

        // Legacy `open -> manager_mut().grant -> save` mutual exclusion on a second resource.
        let barrier2 = Arc::new(Barrier::new(threads));
        let mut handles2 = Vec::with_capacity(threads);
        for tid in 0..threads {
            let d = Arc::clone(&root);
            let b = Arc::clone(&barrier2);
            handles2.push(std::thread::spawn(move || {
                let mut store = DurableLeaseStore::open(d.as_path()).unwrap();
                b.wait();
                store.manager_mut().grant(
                    "maint:gc",
                    format!("legacy-{tid}"),
                    Duration::from_secs(60),
                )?;
                store.save()
            }));
        }
        let mut legacy_wins = 0usize;
        let mut legacy_rejected = 0usize;
        for h in handles2 {
            match h.join().unwrap() {
                Ok(()) => legacy_wins += 1,
                Err(LeaseError::AlreadyHeld { .. }) => legacy_rejected += 1,
                Err(e) => panic!("unexpected legacy lease error: {e:?}"),
            }
        }
        assert_eq!(legacy_wins, 1, "exactly 1 legacy writer must win");
        assert_eq!(legacy_rejected, threads - 1);
        assert!(!lock_path_for(&durable_leases_path(root.as_path())).exists());
    }

    #[test]
    fn stale_lockfile_is_reclaimed_after_threshold() {
        let dir = TempDir::new().unwrap();
        let target = durable_leases_path(dir.path());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let lock = lock_path_for(&target);
        fs::write(&lock, b"pid=999999\n").unwrap();

        std::thread::sleep(Duration::from_millis(25));
        let guard = FileLockGuard::acquire_with(
            &target,
            Duration::from_millis(200),
            Duration::from_millis(10),
        )
        .unwrap();
        assert!(lock.exists());
        drop(guard);
        assert!(!lock.exists());
    }

    #[test]
    fn legacy_v1_leases_json_read_fallback_and_canonical_durable_write() {
        let dir = TempDir::new().unwrap();
        let legacy_path = legacy_v1_leases_path(dir.path());
        let canonical_path = durable_leases_path(dir.path());
        fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();

        // Seed a GA v1.x `arks/leases/leases.json` without `durable.json`.
        let v1_records = vec![LeaseRecord {
            resource_id: "refns:refs/heads/main".into(),
            holder: "v1-agent".into(),
            expires_at_ms: u64::MAX,
        }];
        fs::write(
            &legacy_path,
            serde_json::to_vec_pretty(&v1_records).unwrap(),
        )
        .unwrap();
        assert!(!canonical_path.exists());

        // Opening must transparently load legacy v1.x records via read-fallback.
        let mut store = DurableLeaseStore::open(dir.path()).unwrap();
        assert_eq!(store.path(), canonical_path);
        assert_eq!(
            store
                .manager()
                .inspect("refns:refs/heads/main")
                .map(|r| r.holder.as_str()),
            Some("v1-agent")
        );

        // Mutating and persisting must write canonical `arks/leases/durable.json` preserving v1 lease.
        store
            .grant("maint:gc", "v2-agent", Duration::from_secs(60))
            .unwrap();
        assert!(canonical_path.is_file());

        // Overwriting legacy `leases.json` afterward must NOT shadow canonical `durable.json`.
        let stale_legacy = vec![LeaseRecord {
            resource_id: "refns:refs/heads/stale".into(),
            holder: "stale-agent".into(),
            expires_at_ms: u64::MAX,
        }];
        fs::write(
            &legacy_path,
            serde_json::to_vec_pretty(&stale_legacy).unwrap(),
        )
        .unwrap();

        let mut reopened = DurableLeaseStore::open(dir.path()).unwrap();
        assert_eq!(reopened.manager().snapshot().len(), 2);
        assert!(
            reopened
                .manager()
                .inspect("refns:refs/heads/main")
                .is_some()
        );
        assert!(reopened.manager().inspect("maint:gc").is_some());
        assert!(
            reopened
                .manager()
                .inspect("refns:refs/heads/stale")
                .is_none()
        );

        // Releasing all leases writes empty canonical `durable.json` (`[]`) and never resurrects legacy.
        reopened
            .release("refns:refs/heads/main", "v1-agent")
            .unwrap();
        reopened.release("maint:gc", "v2-agent").unwrap();
        let after_clear = DurableLeaseStore::open(dir.path()).unwrap();
        assert!(after_clear.manager().snapshot().is_empty());
    }

    #[test]
    fn durable_lease_paths_use_chained_join_segments() {
        let root = Path::new("repo-git");
        assert_eq!(leases_dir(root), root.join("arks").join("leases"));
        assert_eq!(
            durable_leases_path(root),
            root.join("arks").join("leases").join("durable.json")
        );
        assert_eq!(
            legacy_v1_leases_path(root),
            root.join("arks").join("leases").join("leases.json")
        );
    }

    #[test]
    fn remove_file_with_retry_is_idempotent_and_timeout_covers_bursts() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("leases.json.lock");
        fs::write(&file, b"pid=1\n").unwrap();
        remove_file_with_retry(&file).unwrap();
        assert!(!file.exists());
        // Removing an already-absent file succeeds cleanly (NotFound -> Ok).
        remove_file_with_retry(&file).unwrap();
        assert!(
            LOCK_TIMEOUT >= Duration::from_secs(30),
            "LOCK_TIMEOUT must accommodate 32-thread NTFS fsync bursts"
        );
    }
}
