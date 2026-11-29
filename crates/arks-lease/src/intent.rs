//! `arks-lease v2`: Scoped Intent Leases bound to `K-Journal` epoch tokens.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §5.2.
//!
//! Coordinates multi-agent swarms *before* overlapping edits occur on:
//! - Path prefixes (`path:<prefix>`, with hierarchical ancestor/descendant overlap checks);
//! - Stable `ChangeUid` revisions (`change:<uid>`).
//!
//! Still additive to Git locks (`lease != skip Git locks` invariant preserved).

use crate::error::LeaseError;
use crate::types::{expiry_from, now_ms};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Prefix for path-prefix scoped intent leases.
pub const PREFIX_INTENT_PATH: &str = "path:";

/// Prefix for `ChangeUid` scoped intent leases.
pub const PREFIX_INTENT_CHANGE: &str = "change:";

/// Relative durable path for v2 intent leases under `$GIT_COMMON_DIR`.
pub const INTENT_LEASES_REL: &str = "arks/leases/intent_v2.json";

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

/// Durable store for `arks-lease v2` Scoped Intent Leases.
#[derive(Debug)]
pub struct IntentLeaseStore {
    path: PathBuf,
    records: Vec<IntentLeaseRecord>,
}

impl IntentLeaseStore {
    pub fn open(common_dir: impl AsRef<Path>) -> Result<Self, LeaseError> {
        let path = common_dir.as_ref().join(INTENT_LEASES_REL);
        let mut store = Self {
            path,
            records: Vec::new(),
        };
        store.reload()?;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn reload(&mut self) -> Result<(), LeaseError> {
        match fs::read(&self.path) {
            Ok(bytes) if bytes.is_empty() => {
                self.records.clear();
                Ok(())
            }
            Ok(bytes) => {
                self.records = serde_json::from_slice(&bytes)
                    .map_err(|e| LeaseError::Corrupt(e.to_string()))?;
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.records.clear();
                Ok(())
            }
            Err(e) => Err(LeaseError::Io(e.to_string())),
        }
    }

    pub fn save(&self) -> Result<(), LeaseError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| LeaseError::Io(e.to_string()))?;
        }
        let bytes = serde_json::to_vec_pretty(&self.records)
            .map_err(|e| LeaseError::Corrupt(e.to_string()))?;
        let pid = std::process::id();
        let seq = INTENT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .path
            .with_file_name(format!(".intent_v2.json.{pid}.{seq}.tmp"));
        let res = (|| -> std::io::Result<()> {
            let mut f = File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            drop(f);
            atomic_rename(&tmp, &self.path)?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(LeaseError::Io(e.to_string()));
        }
        Ok(())
    }

    /// Expire records whose TTL elapsed at `now`.
    pub fn expire_at(&mut self, now: u64) -> usize {
        let before = self.records.len();
        self.records.retain(|r| !r.is_expired_at(now));
        before - self.records.len()
    }

    /// Acquire a path-prefix intent lease (`path:<prefix>`), rejecting hierarchical
    /// overlaps owned by a different active holder.
    pub fn acquire_path(
        &mut self,
        prefix: &str,
        holder: impl Into<String>,
        workspace_id: impl Into<String>,
        journal_epoch: u64,
        ttl: Duration,
        intent_summary: impl Into<String>,
    ) -> Result<IntentLeaseRecord, LeaseError> {
        self.acquire_at(
            intent_path(prefix),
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
        self.expire_at(now);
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
        Ok(rec)
    }

    /// Release an intent lease held by `holder`.
    pub fn release(&mut self, resource_id: &str, holder: &str) -> Result<(), LeaseError> {
        let Some(pos) = self
            .records
            .iter()
            .position(|r| r.resource_id == resource_id)
        else {
            return Err(LeaseError::NotFound(resource_id.to_string()));
        };
        if self.records[pos].holder != holder {
            return Err(LeaseError::NotHeld {
                resource_id: resource_id.to_string(),
                holder: self.records[pos].holder.clone(),
            });
        }
        self.records.remove(pos);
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
    /// another holder's active intent lease at `now`.
    pub fn check_conflicts_at(
        &self,
        holder: &str,
        paths: &[String],
        change_uid: Option<&str>,
        now: u64,
    ) -> Result<(), LeaseError> {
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
                for p in paths {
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

fn atomic_rename(src: &Path, dst: &Path) -> std::io::Result<()> {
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
