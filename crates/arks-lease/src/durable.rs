//! L2 durable lease state under `$GIT_DIR/arks/leases/`.

use crate::error::LeaseError;
use crate::manager::LeaseManager;
use crate::types::LeaseRecord;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_tmp_path(target: &Path) -> PathBuf {
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("leases.json");
    target.with_file_name(format!(".{name}.{pid}.{seq}.tmp"))
}

fn atomic_rename_with_retry(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..16u32 {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 15 => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(
                    5 * u64::from((attempt + 1).min(10)),
                ));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

fn read_file_with_retry(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut last_err = None;
    for attempt in 0..16u32 {
        match fs::read(path) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 15 => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(
                    5 * u64::from((attempt + 1).min(10)),
                ));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("read failed")))
}

/// Relative durable path (stock Git ignores unknown `.git` subtrees).
pub const LEASES_REL: &str = "arks/leases/leases.json";

/// On-disk lease table for L2 (durable across arks processes).
#[derive(Debug)]
pub struct DurableLeaseStore {
    path: PathBuf,
    manager: LeaseManager,
}

impl DurableLeaseStore {
    /// Open or create the durable store under `git_dir`.
    pub fn open(git_dir: impl AsRef<Path>) -> Result<Self, LeaseError> {
        let path = git_dir.as_ref().join(LEASES_REL);
        let mut store = Self {
            path,
            manager: LeaseManager::new(),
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

    /// Load from disk (missing file = empty table).
    pub fn reload(&mut self) -> Result<(), LeaseError> {
        let Some(bytes) =
            read_file_with_retry(&self.path).map_err(|e| LeaseError::Io(e.to_string()))?
        else {
            self.manager = LeaseManager::new();
            return Ok(());
        };
        if bytes.is_empty() {
            self.manager = LeaseManager::new();
            return Ok(());
        }
        let records: Vec<LeaseRecord> =
            serde_json::from_slice(&bytes).map_err(|e| LeaseError::Corrupt(e.to_string()))?;
        self.manager.replace_all(records);
        Ok(())
    }

    /// Persist current manager snapshot atomically using a unique sibling temp file.
    pub fn save(&self) -> Result<(), LeaseError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| LeaseError::Io(e.to_string()))?;
        }
        let records = self.manager.snapshot();
        let bytes =
            serde_json::to_vec_pretty(&records).map_err(|e| LeaseError::Corrupt(e.to_string()))?;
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn durable_lease_32_threads_concurrent_save_no_corruption_or_tmp_leak() {
        let dir =
            std::env::temp_dir().join(format!("arks-lease-v160-concurrent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dir = Arc::new(dir);

        let mut handles = Vec::new();
        for tid in 0..32u32 {
            let d = Arc::clone(&dir);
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
        // Final file must parse cleanly as valid JSON with zero leftover .tmp files.
        let final_store = DurableLeaseStore::open(dir.as_path()).unwrap();
        assert!(!final_store.manager().snapshot().is_empty());
        let leases_dir = dir.join("arks/leases");
        let leftovers: Vec<_> = fs::read_dir(&leases_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
        let _ = fs::remove_dir_all(dir.as_path());
    }
}
