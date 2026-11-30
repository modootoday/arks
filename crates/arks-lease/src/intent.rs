//! `arks-lease v2`: Scoped Intent Leases bound to `K-Journal` epoch tokens.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §5.2.
//!
//! Coordinates multi-agent swarms *before* overlapping edits occur on:
//! - Path prefixes (`path:<prefix>`, with hierarchical ancestor/descendant overlap checks);
//! - Stable `ChangeUid` revisions (`change:<uid>`).
//!
//! Still additive to Git locks (`lease != skip Git locks` invariant preserved).

use crate::durable::{FileLockGuard, atomic_rename_with_retry, read_file_with_retry};
use crate::error::LeaseError;
use crate::types::{expiry_from, now_ms};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Prefix for path-prefix scoped intent leases.
pub const PREFIX_INTENT_PATH: &str = "path:";

/// Prefix for `ChangeUid` scoped intent leases.
pub const PREFIX_INTENT_CHANGE: &str = "change:";

/// Relative durable path for scoped intent leases under `$GIT_COMMON_DIR`.
pub const INTENT_LEASES_REL: &str = "arks/leases/intent.json";

static INTENT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Build a canonical `path:<prefix>` resource ID.
pub fn intent_path(prefix: impl AsRef<str>) -> String {
    let raw = prefix.as_ref().trim();
    let stripped = raw.strip_prefix(PREFIX_INTENT_PATH).unwrap_or(raw);
    let norm = normalize_rel_prefix(stripped);
    format!("{PREFIX_INTENT_PATH}{norm}")
}

/// Build a canonical `change:<uid>` resource ID.
pub fn intent_change(change_uid: impl AsRef<str>) -> String {
    let raw = change_uid.as_ref().trim();
    let stripped = raw.strip_prefix(PREFIX_INTENT_CHANGE).unwrap_or(raw);
    format!("{PREFIX_INTENT_CHANGE}{}", stripped.to_ascii_lowercase())
}

/// Validate and normalize a repository-relative path prefix for intent leases.
///
/// Rejects NUL bytes, leading `/` or `\` separators, and any `..` traversal
/// component. Accepts an optional leading `path:` resource prefix.
pub fn validate_rel_prefix(path: &str) -> Result<String, LeaseError> {
    if path.contains('\0') {
        return Err(LeaseError::InvalidPath(
            "path prefix must not contain NUL bytes".into(),
        ));
    }
    let trimmed = path.trim();
    let stripped = trimmed
        .strip_prefix(PREFIX_INTENT_PATH)
        .unwrap_or(trimmed)
        .trim();
    if stripped.starts_with('/')
        || stripped.starts_with('\\')
        || (stripped.len() >= 2
            && stripped.as_bytes()[0].is_ascii_alphabetic()
            && stripped.as_bytes()[1] == b':')
    {
        return Err(LeaseError::InvalidPath(format!(
            "path prefix must be repository-relative (leading separator or drive prefix rejected): {path:?}"
        )));
    }
    let normalized = stripped.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." {
            continue;
        }
        if s == ".." {
            return Err(LeaseError::InvalidPath(format!(
                "path traversal '..' is not allowed in intent lease prefix: {path:?}"
            )));
        }
        parts.push(s);
    }
    Ok(parts.join("/"))
}

/// Normalize a repository-relative path prefix for hierarchical overlap detection.
pub fn normalize_rel_prefix(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." {
            continue;
        }
        parts.push(s);
    }
    parts.join("/")
}

/// True iff two normalized path prefixes overlap hierarchically
/// (e.g., `src/auth` overlaps `src/auth/jwt.rs` and `""` overlaps everything).
pub fn path_prefixes_overlap(a: &str, b: &str) -> bool {
    let na = normalize_rel_prefix(a);
    let nb = normalize_rel_prefix(b);
    if na.is_empty() || nb.is_empty() || na == nb {
        return true;
    }
    na.starts_with(&format!("{nb}/")) || nb.starts_with(&format!("{na}/"))
}

/// Scoped Intent Lease record bound to a `K-Journal` epoch token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentLeaseRecord {
    pub resource_id: String,
    pub holder: String,
    pub workspace_id: String,
    pub journal_epoch: u64,
    pub expires_at_ms: u64,
    #[serde(default)]
    pub intent_summary: String,
}

impl IntentLeaseRecord {
    pub fn is_expired_at(&self, now: u64) -> bool {
        now >= self.expires_at_ms
    }

    pub fn path_prefix(&self) -> Option<&str> {
        self.resource_id.strip_prefix(PREFIX_INTENT_PATH)
    }

    pub fn change_uid(&self) -> Option<&str> {
        self.resource_id.strip_prefix(PREFIX_INTENT_CHANGE)
    }
}

/// Canonical scoped intent lease file path (`<common_dir>/arks/leases/intent.json`).
///
/// Uses chained `.join(...)` segments instead of a slash-delimited string so
/// Win32 `\\?\` verbatim paths resolve cleanly on Windows.
pub fn intent_leases_path(common_dir: &Path) -> PathBuf {
    common_dir.join("arks").join("leases").join("intent.json")
}

/// Durable store for `arks-lease v2` Scoped Intent Leases.
#[derive(Debug)]
pub struct IntentLeaseStore {
    path: PathBuf,
    records: Vec<IntentLeaseRecord>,
    dirty: AtomicBool,
    pending_expire_now: Mutex<Option<u64>>,
}

impl IntentLeaseStore {
    pub fn open(common_dir: impl AsRef<Path>) -> Result<Self, LeaseError> {
        let path = intent_leases_path(common_dir.as_ref());
        let mut store = Self {
            path,
            records: Vec::new(),
            dirty: AtomicBool::new(false),
            pending_expire_now: Mutex::new(None),
        };
        store.reload()?;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read_records_unlocked(&self) -> Result<Vec<IntentLeaseRecord>, LeaseError> {
        let Some(bytes) =
            read_file_with_retry(&self.path).map_err(|e| LeaseError::Io(e.to_string()))?
        else {
            return Ok(Vec::new());
        };
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_slice(&bytes).map_err(|e| LeaseError::Corrupt(e.to_string()))
    }

    fn write_records_unlocked(&self, records: &[IntentLeaseRecord]) -> Result<(), LeaseError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| LeaseError::Io(e.to_string()))?;
        }
        let bytes =
            serde_json::to_vec_pretty(records).map_err(|e| LeaseError::Corrupt(e.to_string()))?;
        let pid = std::process::id();
        let seq = INTENT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .path
            .with_file_name(format!(".intent.json.{pid}.{seq}.tmp"));
        let res = (|| -> std::io::Result<()> {
            let mut f = File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            drop(f);
            atomic_rename_with_retry(&tmp, &self.path)?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(LeaseError::Io(e.to_string()));
        }
        Ok(())
    }

    pub fn reload(&mut self) -> Result<(), LeaseError> {
        self.records = self.read_records_unlocked()?;
        self.dirty.store(false, Ordering::Release);
        if let Ok(mut pending) = self.pending_expire_now.lock() {
            *pending = None;
        }
        Ok(())
    }

    /// Persist pending local changes atomically under `<intent.json>.lock`.
    ///
    /// Mutating operations (`acquire_*`, `release`) already reload, validate,
    /// and persist atomically under the lockfile, so a follow-up `save()` is a
    /// safe no-op that will not clobber concurrent writers.
    pub fn save(&self) -> Result<(), LeaseError> {
        let is_dirty = self.dirty.load(Ordering::Acquire);
        if !is_dirty && self.path.exists() {
            return Ok(());
        }
        let _lock = FileLockGuard::acquire(&self.path)?;
        let pending_expire = self
            .pending_expire_now
            .lock()
            .map_err(|_| LeaseError::Io("intent expire mutex poisoned".into()))?
            .take();

        if let Some(now) = pending_expire {
            let mut disk = self.read_records_unlocked()?;
            disk.retain(|r| !r.is_expired_at(now));
            self.write_records_unlocked(&disk)?;
        } else if !self.path.exists() || is_dirty {
            self.write_records_unlocked(&self.records)?;
        }
        self.dirty.store(false, Ordering::Release);
        Ok(())
    }

    /// Expire records whose TTL elapsed at `now`.
    pub fn expire_at(&mut self, now: u64) -> usize {
        let before = self.records.len();
        self.records.retain(|r| !r.is_expired_at(now));
        let removed = before - self.records.len();
        if removed > 0 {
            self.dirty.store(true, Ordering::Release);
            if let Ok(mut pending) = self.pending_expire_now.lock() {
                *pending = Some(now);
            }
        }
        removed
    }

    /// Acquire a path-prefix intent lease (`path:<prefix>`), rejecting path
    /// traversal and hierarchical overlaps owned by a different active holder.
    pub fn acquire_path(
        &mut self,
        prefix: &str,
        holder: impl Into<String>,
        workspace_id: impl Into<String>,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: impl Into<String>,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        let norm = validate_rel_prefix(prefix)?;
        self.acquire_at(
            format!("{PREFIX_INTENT_PATH}{norm}"),
            holder.into(),
            workspace_id.into(),
            journal_epoch,
            ttl,
            intent_summary.into(),
            now_ms(),
        )
    }

    /// Acquire a `ChangeUid` intent lease (`change:<uid>`).
    pub fn acquire_change(
        &mut self,
        change_uid: &str,
        holder: impl Into<String>,
        workspace_id: impl Into<String>,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: impl Into<String>,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        self.acquire_at(
            intent_change(change_uid),
            holder.into(),
            workspace_id.into(),
            journal_epoch,
            ttl,
            intent_summary.into(),
            now_ms(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn acquire_at(
        &mut self,
        resource_id: String,
        holder: String,
        workspace_id: String,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: String,
        now: u64,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        let resource_id = if let Some(raw_path) = resource_id.strip_prefix(PREFIX_INTENT_PATH) {
            let norm = validate_rel_prefix(raw_path)?;
            format!("{PREFIX_INTENT_PATH}{norm}")
        } else {
            resource_id
        };

        let _lock = FileLockGuard::acquire(&self.path)?;
        self.records = self.read_records_unlocked()?;
        self.records.retain(|r| !r.is_expired_at(now));
        let req_path = resource_id.strip_prefix(PREFIX_INTENT_PATH);

        for existing in &self.records {
            if existing.holder == holder {
                continue;
            }
            if existing.resource_id == resource_id {
                return Err(LeaseError::AlreadyHeld {
                    resource_id: existing.resource_id.clone(),
                    holder: existing.holder.clone(),
                });
            }
            if let (Some(a), Some(b)) = (req_path, existing.path_prefix()) {
                if path_prefixes_overlap(a, b) {
                    return Err(LeaseError::AlreadyHeld {
                        resource_id: existing.resource_id.clone(),
                        holder: existing.holder.clone(),
                    });
                }
            }
        }

        // Renew if same holder already holds exact resource.
        self.records
            .retain(|r| !(r.holder == holder && r.resource_id == resource_id));
        let rec = IntentLeaseRecord {
            resource_id,
            holder,
            workspace_id,
            journal_epoch,
            expires_at_ms: expiry_from(now, ttl),
            intent_summary,
        };
        self.records.push(rec.clone());
        self.records.sort_by(|a, b| {
            a.resource_id
                .cmp(&b.resource_id)
                .then_with(|| a.holder.cmp(&b.holder))
        });
        self.write_records_unlocked(&self.records)?;
        self.dirty.store(false, Ordering::Release);
        if let Ok(mut pending) = self.pending_expire_now.lock() {
            *pending = None;
        }
        Ok(rec)
    }

    /// Release an intent lease held by `holder` atomically under lockfile.
    pub fn release(&mut self, resource_id: &str, holder: &str) -> Result<(), LeaseError> {
        let canonical = if let Some(raw_path) = resource_id.strip_prefix(PREFIX_INTENT_PATH) {
            let norm = validate_rel_prefix(raw_path)?;
            format!("{PREFIX_INTENT_PATH}{norm}")
        } else {
            resource_id.to_string()
        };

        let _lock = FileLockGuard::acquire(&self.path)?;
        self.records = self.read_records_unlocked()?;
        let Some(pos) = self.records.iter().position(|r| r.resource_id == canonical) else {
            return Err(LeaseError::NotFound(canonical));
        };
        if self.records[pos].holder != holder {
            return Err(LeaseError::NotHeld {
                resource_id: canonical,
                holder: self.records[pos].holder.clone(),
            });
        }
        self.records.remove(pos);
        self.write_records_unlocked(&self.records)?;
        self.dirty.store(false, Ordering::Release);
        if let Ok(mut pending) = self.pending_expire_now.lock() {
            *pending = None;
        }
        Ok(())
    }

    /// Return all non-expired intent leases at `now`.
    pub fn active_at(&self, now: u64) -> Vec<IntentLeaseRecord> {
        self.records
            .iter()
            .filter(|r| !r.is_expired_at(now))
            .cloned()
            .collect()
    }

    /// Return all non-expired intent leases as of current wall clock.
    pub fn list_active(&self) -> Vec<IntentLeaseRecord> {
        self.active_at(now_ms())
    }

    /// Return active leased `ChangeUid`s (lowercased) for `leased()` revset evaluation.
    pub fn active_leased_changes(&self) -> BTreeSet<String> {
        self.list_active()
            .into_iter()
            .filter_map(|r| r.change_uid().map(str::to_string))
            .collect()
    }

    /// Verify that a candidate write for `paths` or `change_uid` does not violate
    /// another holder's active intent lease at `now`, rejecting invalid traversal paths.
    pub fn check_conflicts_at(
        &self,
        holder: &str,
        paths: &[String],
        change_uid: Option<&str>,
        now: u64,
    ) -> Result<(), LeaseError> {
        let mut norm_paths = Vec::with_capacity(paths.len());
        for p in paths {
            norm_paths.push(validate_rel_prefix(p)?);
        }
        let norm_change = change_uid.map(str::to_ascii_lowercase);
        for rec in &self.records {
            if rec.is_expired_at(now) || rec.holder == holder {
                continue;
            }
            if let (Some(c_req), Some(c_held)) = (norm_change.as_deref(), rec.change_uid()) {
                if c_req == c_held {
                    return Err(LeaseError::AlreadyHeld {
                        resource_id: rec.resource_id.clone(),
                        holder: rec.holder.clone(),
                    });
                }
            }
            if let Some(held_prefix) = rec.path_prefix() {
                for p in &norm_paths {
                    if path_prefixes_overlap(p, held_prefix) {
                        return Err(LeaseError::AlreadyHeld {
                            resource_id: rec.resource_id.clone(),
                            holder: rec.holder.clone(),
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::durable::lock_path_for;
    use std::sync::{Arc, Barrier};
    use tempfile::TempDir;

    #[test]
    fn intent_lease_multithread_mutual_exclusion_and_zero_lost_updates() {
        let dir = TempDir::new().unwrap();
        let root = Arc::new(dir.path().to_path_buf());
        let threads = 16usize;

        // Phase 1: 16 threads race on overlapping path prefixes -> strictly 1 winner.
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);
        for tid in 0..threads {
            let d = Arc::clone(&root);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let mut store = IntentLeaseStore::open(d.as_path()).unwrap();
                let prefix = if tid % 2 == 0 {
                    "src/auth"
                } else {
                    "src/auth/jwt.rs"
                };
                b.wait();
                let res = store.acquire_path(
                    prefix,
                    format!("agent-{tid}"),
                    format!("ws-{tid}"),
                    tid as u64 + 1,
                    Duration::from_secs(60),
                    "contended auth edit",
                );
                if res.is_ok() {
                    store.save().unwrap();
                }
                res
            }));
        }
        let mut winners = 0usize;
        let mut rejected = 0usize;
        for h in handles {
            match h.join().unwrap() {
                Ok(_) => winners += 1,
                Err(LeaseError::AlreadyHeld { .. }) => rejected += 1,
                Err(e) => panic!("unexpected intent lease error: {e:?}"),
            }
        }
        assert_eq!(winners, 1, "exactly one overlapping intent writer must win");
        assert_eq!(rejected, threads - 1);

        // Phase 2: 16 threads acquire disjoint prefixes concurrently + call save() -> zero lost updates.
        let barrier2 = Arc::new(Barrier::new(threads));
        let mut handles2 = Vec::with_capacity(threads);
        for tid in 0..threads {
            let d = Arc::clone(&root);
            let b = Arc::clone(&barrier2);
            handles2.push(std::thread::spawn(move || {
                let mut store = IntentLeaseStore::open(d.as_path()).unwrap();
                b.wait();
                store
                    .acquire_path(
                        &format!("crates/mod-{tid:02}"),
                        format!("agent-{tid}"),
                        format!("ws-{tid}"),
                        100 + tid as u64,
                        Duration::from_secs(60),
                        "disjoint edit",
                    )
                    .unwrap();
                store.save().unwrap();
            }));
        }
        for h in handles2 {
            h.join().unwrap();
        }
        let final_store = IntentLeaseStore::open(root.as_path()).unwrap();
        let active = final_store.list_active();
        assert_eq!(
            active.len(),
            1 + threads,
            "1 winner from phase 1 + all {threads} disjoint leases from phase 2 must survive"
        );
        assert!(!lock_path_for(&intent_leases_path(root.as_path())).exists());
    }

    #[test]
    fn intent_lease_rejects_path_traversal_leading_sep_and_nul() {
        let dir = TempDir::new().unwrap();
        let mut store = IntentLeaseStore::open(dir.path()).unwrap();

        let bad_paths = [
            "..",
            "../etc/passwd",
            "src/../secret",
            "src/..",
            "src\\..\\secret",
            "/etc/passwd",
            "\\windows\\system32",
            "src/auth\0evil",
            "path:../escape",
            "path:/abs/path",
        ];

        for bad in bad_paths {
            let err = store
                .acquire_path(
                    bad,
                    "agent-a",
                    "ws-a",
                    1,
                    Duration::from_secs(60),
                    "bad path",
                )
                .unwrap_err();
            assert!(
                matches!(err, LeaseError::InvalidPath(_)),
                "expected InvalidPath for acquire_path({bad:?}), got {err:?}"
            );

            let err_at = store
                .acquire_at(
                    format!("{PREFIX_INTENT_PATH}{bad}"),
                    "agent-a".into(),
                    "ws-a".into(),
                    1,
                    Duration::from_secs(60),
                    "bad path".into(),
                    now_ms(),
                )
                .unwrap_err();
            assert!(
                matches!(err_at, LeaseError::InvalidPath(_)),
                "expected InvalidPath for acquire_at({bad:?}), got {err_at:?}"
            );

            let err_chk = store
                .check_conflicts_at("agent-b", &[bad.to_string()], None, now_ms())
                .unwrap_err();
            assert!(
                matches!(err_chk, LeaseError::InvalidPath(_)),
                "expected InvalidPath for check_conflicts_at({bad:?}), got {err_chk:?}"
            );
        }

        // Valid normalized relative paths still succeed and detect hierarchical overlaps.
        let rec = store
            .acquire_path(
                "src/./auth\\sub/",
                "agent-a",
                "ws-a",
                2,
                Duration::from_secs(60),
                "ok",
            )
            .unwrap();
        assert_eq!(rec.resource_id, "path:src/auth/sub");
        assert!(matches!(
            store.check_conflicts_at("agent-b", &["src/auth/sub/jwt.rs".into()], None, now_ms()),
            Err(LeaseError::AlreadyHeld { .. })
        ));
    }

    #[test]
    fn intent_lease_clean_cutover_ignores_legacy_intent_v2_file() {
        let dir = TempDir::new().unwrap();
        let leases_dir = crate::durable::leases_dir(dir.path());
        fs::create_dir_all(&leases_dir).unwrap();

        let legacy_path = leases_dir.join("intent_v2.json");
        let legacy_records = vec![IntentLeaseRecord {
            resource_id: "path:src/legacy".into(),
            holder: "old-agent".into(),
            workspace_id: "ws-old".into(),
            journal_epoch: 1,
            expires_at_ms: u64::MAX,
            intent_summary: "legacy".into(),
        }];
        fs::write(&legacy_path, serde_json::to_vec(&legacy_records).unwrap()).unwrap();

        // Clean cutover: must open canonical `arks/leases/intent.json` and NOT read `intent_v2.json`.
        let mut store = IntentLeaseStore::open(dir.path()).unwrap();
        assert_eq!(store.path(), intent_leases_path(dir.path()));
        assert!(store.list_active().is_empty());

        store
            .acquire_path(
                "src/canonical",
                "new-agent",
                "ws-new",
                2,
                Duration::from_secs(60),
                "canonical",
            )
            .unwrap();
        assert!(intent_leases_path(dir.path()).is_file());
    }

    #[test]
    fn intent_leases_path_uses_chained_join_segments() {
        let root = Path::new("repo-git");
        assert_eq!(
            intent_leases_path(root),
            root.join("arks").join("leases").join("intent.json")
        );
    }
}
