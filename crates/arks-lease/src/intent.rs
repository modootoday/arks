//! `arks-lease v2`: Scoped Intent Leases bound to `K-Journal` epoch tokens.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §5.2.
//!
//! Coordinates multi-agent swarms *before* overlapping edits occur on:
//! - Path prefixes (`path:<prefix>`, with hierarchical ancestor/descendant overlap checks);
//! - Code symbols (`symbol:<path>#<kind>:<name>`, permitting disjoint same-file symbol edits);
//! - Stable `ChangeUid` revisions (`change:<uid>`).
//!
//! Still additive to Git locks (`lease != skip Git locks` invariant preserved).

use crate::durable::{FileLockGuard, atomic_rename_with_retry, read_file_with_retry};
use crate::error::LeaseError;
use crate::types::{expiry_from, now_ms};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

pub use crate::rules::{
    IntentConflictDiagnostic, IntentLeaseRecord, PREFIX_INTENT_CHANGE, PREFIX_INTENT_PATH,
    PREFIX_INTENT_SYMBOL, SymbolLeaseRef, check_intent_conflicts_pure, intent_change, intent_path,
    intent_symbol, normalize_rel_prefix, parse_symbol_ref, path_prefixes_overlap, symbols_overlap,
    validate_rel_prefix,
};

/// Relative durable path for scoped intent leases under `$GIT_COMMON_DIR`.
pub const INTENT_LEASES_REL: &str = "arks/leases/intent.json";

static INTENT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Canonical scoped intent lease file path (`<common_dir>/arks/leases/intent.json`).
///
/// Uses chained `.join(...)` segments instead of a slash-delimited string so
/// Win32 `\\?\` verbatim paths resolve cleanly on Windows.
pub fn intent_leases_path(common_dir: &Path) -> PathBuf {
    common_dir.join("arks").join("leases").join("intent.json")
}

fn canonicalize_resource_id(resource_id: &str) -> Result<String, LeaseError> {
    if let Some(raw_path) = resource_id.strip_prefix(PREFIX_INTENT_PATH) {
        let norm = validate_rel_prefix(raw_path)?;
        Ok(format!("{PREFIX_INTENT_PATH}{norm}"))
    } else if resource_id.starts_with(PREFIX_INTENT_SYMBOL) {
        intent_symbol(resource_id)
    } else if resource_id.starts_with(PREFIX_INTENT_CHANGE) {
        Ok(intent_change(resource_id))
    } else {
        Ok(resource_id.to_string())
    }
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
        self.acquire_path_with_lane(
            prefix,
            holder,
            workspace_id,
            journal_epoch,
            ttl,
            intent_summary,
            None,
        )
    }

    /// Acquire a path-prefix intent lease optionally bound to a virtual lane.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_path_with_lane(
        &mut self,
        prefix: &str,
        holder: impl Into<String>,
        workspace_id: impl Into<String>,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: impl Into<String>,
        lane: Option<String>,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        let norm = validate_rel_prefix(prefix)?;
        self.acquire_at_with_lane(
            format!("{PREFIX_INTENT_PATH}{norm}"),
            holder.into(),
            workspace_id.into(),
            journal_epoch,
            ttl,
            intent_summary.into(),
            lane,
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
        self.acquire_change_with_lane(
            change_uid,
            holder,
            workspace_id,
            journal_epoch,
            ttl,
            intent_summary,
            None,
        )
    }

    /// Acquire a `ChangeUid` intent lease optionally bound to a virtual lane.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_change_with_lane(
        &mut self,
        change_uid: &str,
        holder: impl Into<String>,
        workspace_id: impl Into<String>,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: impl Into<String>,
        lane: Option<String>,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        self.acquire_at_with_lane(
            intent_change(change_uid),
            holder.into(),
            workspace_id.into(),
            journal_epoch,
            ttl,
            intent_summary.into(),
            lane,
            now_ms(),
        )
    }

    /// Acquire a symbol-level intent lease (`symbol:<path>#<kind>:<name>`), allowing
    /// disjoint symbols in the same file while rejecting colliding symbols or
    /// covering path leases held by other actors.
    pub fn acquire_symbol(
        &mut self,
        symbol: &str,
        holder: impl Into<String>,
        workspace_id: impl Into<String>,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: impl Into<String>,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        self.acquire_symbol_with_lane(
            symbol,
            holder,
            workspace_id,
            journal_epoch,
            ttl,
            intent_summary,
            None,
        )
    }

    /// Acquire a symbol-level intent lease optionally bound to a virtual lane.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_symbol_with_lane(
        &mut self,
        symbol: &str,
        holder: impl Into<String>,
        workspace_id: impl Into<String>,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: impl Into<String>,
        lane: Option<String>,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        let canonical = intent_symbol(symbol)?;
        self.acquire_at_with_lane(
            canonical,
            holder.into(),
            workspace_id.into(),
            journal_epoch,
            ttl,
            intent_summary.into(),
            lane,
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
        self.acquire_at_with_lane(
            resource_id,
            holder,
            workspace_id,
            journal_epoch,
            ttl,
            intent_summary,
            None,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn acquire_at_with_lane(
        &mut self,
        resource_id: String,
        holder: String,
        workspace_id: String,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: String,
        lane: Option<String>,
        now: u64,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        let resource_id = canonicalize_resource_id(&resource_id)?;

        let _lock = FileLockGuard::acquire(&self.path)?;
        self.records = self.read_records_unlocked()?;
        self.records.retain(|r| !r.is_expired_at(now));

        // Evaluate typed path/symbol/change collisions via the pure WASM rules module.
        let mut req_paths = Vec::new();
        let mut req_symbols = Vec::new();
        let mut req_change = None;
        if let Some(path) = resource_id.strip_prefix(PREFIX_INTENT_PATH) {
            req_paths.push(path.to_string());
        } else if resource_id.starts_with(PREFIX_INTENT_SYMBOL) {
            req_symbols.push(resource_id.clone());
        } else if let Some(uid) = resource_id.strip_prefix(PREFIX_INTENT_CHANGE) {
            req_change = Some(uid);
        }

        if let Err(diag) = check_intent_conflicts_pure(
            &self.records,
            &holder,
            &req_paths,
            &req_symbols,
            req_change,
            now,
        ) {
            return Err(LeaseError::AlreadyHeld {
                resource_id: diag.held_resource,
                holder: diag.holder,
            });
        }

        // Preserve exact-ID mutual exclusion for opaque non-prefixed resource IDs.
        for existing in &self.records {
            if existing.holder != holder && existing.resource_id == resource_id {
                return Err(LeaseError::AlreadyHeld {
                    resource_id: existing.resource_id.clone(),
                    holder: existing.holder.clone(),
                });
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
            lane,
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
        let canonical = canonicalize_resource_id(resource_id)?;

        let _lock = FileLockGuard::acquire(&self.path)?;
        self.records = self.read_records_unlocked()?;
        let Some(pos) = self.records.iter().position(|r| r.resource_id == canonical) else {
            return Err(LeaseError::NotFound(canonical));
        };
        if self.records[pos].holder != holder {
            return Err(LeaseError::NotHeld {
                resource_id: canonical,
                holder: self.records[pos].holder.clone(),
                requester: holder.to_string(),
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

    /// Renew an active path-prefix intent lease (`path:<prefix>`), preserving its `journal_epoch`.
    pub fn renew_path(
        &mut self,
        prefix: &str,
        holder: impl Into<String>,
        lane: Option<String>,
        ttl: Duration,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        let norm = validate_rel_prefix(prefix)?;
        self.renew_at(
            format!("{PREFIX_INTENT_PATH}{norm}"),
            holder.into(),
            lane,
            ttl,
            now_ms(),
        )
    }

    /// Renew an active `ChangeUid` intent lease (`change:<uid>`), preserving its `journal_epoch`.
    pub fn renew_change(
        &mut self,
        change_uid: &str,
        holder: impl Into<String>,
        lane: Option<String>,
        ttl: Duration,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        self.renew_at(
            intent_change(change_uid),
            holder.into(),
            lane,
            ttl,
            now_ms(),
        )
    }

    /// Renew an active symbol-level intent lease (`symbol:<path>#<kind>:<name>`), preserving its `journal_epoch`.
    pub fn renew_symbol(
        &mut self,
        symbol: &str,
        holder: impl Into<String>,
        lane: Option<String>,
        ttl: Duration,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        let canonical = intent_symbol(symbol)?;
        self.renew_at(canonical, holder.into(), lane, ttl, now_ms())
    }

    /// Renew an active intent lease at `now`, extending `expires_at_ms` while preserving `journal_epoch`.
    pub fn renew_at(
        &mut self,
        resource_id: String,
        holder: String,
        lane: Option<String>,
        ttl: Duration,
        now: u64,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        let canonical = canonicalize_resource_id(&resource_id)?;

        let _lock = FileLockGuard::acquire(&self.path)?;
        self.records = self.read_records_unlocked()?;
        self.records.retain(|r| !r.is_expired_at(now));

        let Some(pos) = self.records.iter().position(|r| r.resource_id == canonical) else {
            return Err(LeaseError::NotFound(canonical));
        };
        if self.records[pos].holder != holder {
            return Err(LeaseError::NotHeld {
                resource_id: canonical,
                holder: self.records[pos].holder.clone(),
                requester: holder,
            });
        }
        if let Some(req_lane) = lane.as_deref()
            && self.records[pos].lane.as_deref() != Some(req_lane)
        {
            return Err(LeaseError::NotHeld {
                resource_id: canonical,
                holder: format!(
                    "{} (lane {})",
                    self.records[pos].holder,
                    self.records[pos].lane.as_deref().unwrap_or("none")
                ),
                requester: format!("{holder} (lane {req_lane})"),
            });
        }
        self.records[pos].expires_at_ms = expiry_from(now, ttl);
        let updated = self.records[pos].clone();
        self.write_records_unlocked(&self.records)?;
        self.dirty.store(false, Ordering::Release);
        if let Ok(mut pending) = self.pending_expire_now.lock() {
            *pending = None;
        }
        Ok(updated)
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

    /// Remove intent leases bound to lanes missing from `surviving_lanes` or whose
    /// `journal_epoch` exceeds `max_epoch` (used during `op restore` / `undo` reconciliation).
    pub fn prune_to_op_state(
        &mut self,
        surviving_lanes: &BTreeSet<String>,
        max_epoch: u64,
    ) -> Result<usize, LeaseError> {
        let _lock = FileLockGuard::acquire(&self.path)?;
        let mut disk = self.read_records_unlocked()?;
        let before = disk.len();
        disk.retain(|r| {
            let lane_ok = r
                .lane
                .as_deref()
                .is_none_or(|l| surviving_lanes.contains(l));
            lane_ok && r.journal_epoch <= max_epoch
        });
        let removed = before - disk.len();
        if removed > 0 {
            self.write_records_unlocked(&disk)?;
        }
        self.records = disk;
        self.dirty.store(false, Ordering::Release);
        if let Ok(mut pending) = self.pending_expire_now.lock() {
            *pending = None;
        }
        Ok(removed)
    }

    /// Validate candidate paths/symbols and return structured conflict diagnostics if any
    /// active lease owned by another actor overlaps at `now`.
    pub fn diagnose_conflicts_at(
        &self,
        holder: &str,
        paths: &[String],
        symbols: &[String],
        change_uid: Option<&str>,
        now: u64,
    ) -> Result<Option<IntentConflictDiagnostic>, LeaseError> {
        let mut norm_paths = Vec::with_capacity(paths.len());
        for p in paths {
            norm_paths.push(validate_rel_prefix(p)?);
        }
        let mut norm_symbols = Vec::with_capacity(symbols.len());
        for s in symbols {
            norm_symbols.push(intent_symbol(s)?);
        }
        match check_intent_conflicts_pure(
            &self.records,
            holder,
            &norm_paths,
            &norm_symbols,
            change_uid,
            now,
        ) {
            Ok(()) => Ok(None),
            Err(diag) => Ok(Some(diag)),
        }
    }

    /// Verify that a candidate write for `paths`, `symbols`, or `change_uid` does not
    /// violate another holder's active intent lease at `now`, rejecting invalid paths or
    /// malformed symbol references fail-closed.
    pub fn check_conflicts_full_at(
        &self,
        holder: &str,
        paths: &[String],
        symbols: &[String],
        change_uid: Option<&str>,
        now: u64,
    ) -> Result<(), LeaseError> {
        match self.diagnose_conflicts_at(holder, paths, symbols, change_uid, now)? {
            None => Ok(()),
            Some(diag) => Err(LeaseError::AlreadyHeld {
                resource_id: diag.held_resource,
                holder: diag.holder,
            }),
        }
    }

    /// Alias for [`Self::check_conflicts_full_at`] checking path, symbol, and change leases.
    pub fn check_conflicts_with_symbols_at(
        &self,
        holder: &str,
        paths: &[String],
        symbols: &[String],
        change_uid: Option<&str>,
        now: u64,
    ) -> Result<(), LeaseError> {
        self.check_conflicts_full_at(holder, paths, symbols, change_uid, now)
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
        self.check_conflicts_full_at(holder, paths, &[], change_uid, now)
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
            lane: None,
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

    #[test]
    fn intent_lease_lane_field_round_trips_and_defaults_to_none() {
        let dir = TempDir::new().unwrap();
        let mut store = IntentLeaseStore::open(dir.path()).unwrap();
        let rec = store
            .acquire_path_with_lane(
                "src/auth",
                "agent-auth",
                "ws-auth",
                7,
                Duration::from_secs(60),
                "auth lane work",
                Some("feat-auth".into()),
            )
            .unwrap();
        assert_eq!(rec.lane.as_deref(), Some("feat-auth"));

        let reloaded = IntentLeaseStore::open(dir.path()).unwrap();
        let active = reloaded.list_active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].lane.as_deref(), Some("feat-auth"));

        // Legacy JSON without `lane` deserializes with `lane: None`.
        let legacy_json = r#"{"resource_id":"path:src/old","holder":"h1","workspace_id":"w1","journal_epoch":1,"expires_at_ms":9999999999999,"intent_summary":"old"}"#;
        let parsed: IntentLeaseRecord = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.lane, None);
    }

    #[test]
    fn intent_lease_renew_extends_expiry_preserves_epoch_and_rejects_expired_or_stolen() {
        let dir = TempDir::new().unwrap();
        let mut store = IntentLeaseStore::open(dir.path()).unwrap();
        let base_t = 1_000_000u64;
        let rec = store
            .acquire_at_with_lane(
                "path:pkg-a".into(),
                "a".into(),
                "ws-a".into(),
                7,
                Duration::from_secs(10),
                "work".into(),
                Some("la".into()),
                base_t,
            )
            .unwrap();
        assert_eq!(rec.journal_epoch, 7);

        let renewed = store
            .renew_at(
                "path:pkg-a".into(),
                "a".into(),
                Some("la".into()),
                Duration::from_secs(60),
                base_t + 5_000,
            )
            .unwrap();
        assert_eq!(renewed.journal_epoch, 7);
        assert!(renewed.expires_at_ms > rec.expires_at_ms);

        // Renewing after TTL expiry returns NotFound.
        let expired_err = store
            .renew_at(
                "path:pkg-a".into(),
                "a".into(),
                Some("la".into()),
                Duration::from_secs(60),
                renewed.expires_at_ms + 1,
            )
            .unwrap_err();
        assert!(matches!(expired_err, LeaseError::NotFound(_)));

        // Re-acquiring by another holder fences expired holder from renewing.
        store
            .acquire_at_with_lane(
                "path:pkg-a".into(),
                "b".into(),
                "ws-b".into(),
                8,
                Duration::from_secs(60),
                "takeover".into(),
                Some("lb".into()),
                renewed.expires_at_ms + 2,
            )
            .unwrap();
        let stolen_err = store
            .renew_at(
                "path:pkg-a".into(),
                "a".into(),
                Some("la".into()),
                Duration::from_secs(60),
                renewed.expires_at_ms + 3,
            )
            .unwrap_err();
        assert!(matches!(stolen_err, LeaseError::NotHeld { .. }));
    }
}
