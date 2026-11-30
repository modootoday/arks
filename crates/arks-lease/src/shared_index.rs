//! M26 shared-index N-way coordinator (additive to L3 worktree/ref-shard).
//!
//! Protocol (normative):
//! 1. Exclusive product lease on [`SHARED_INDEX_RESOURCE`] (`index:shared`).
//! 2. Mutate `$GIT_DIR/index` only via `arks-index` lock write
//!    (`index.lock` O_CREAT|O_EXCL → rename) — lease ≠ skip Git locks.
//! 3. Release the lease.
//!
//! Cite: [api-lockfile](https://git-scm.com/docs/api-lockfile),
//! [gitformat-index](https://git-scm.com/docs/gitformat-index),
//! `.spec/adr/20261110074000-…adr.md`.
//! Gate: **G34** (≠ G22/G24). Zero gix. No CELIR ObjectStore.

use crate::error::LeaseError;
use crate::manager::LeaseManager;
use crate::resource::index_scope;
use arks_index::{Index, IndexEntry, sort_entries};
use arks_oid::OidKind;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// Typed exclusive resource for the shared Git index writer path.
pub const SHARED_INDEX_RESOURCE: &str = "index:shared";

/// Canonical resource id (stable with [`index_scope`]).
pub fn shared_index_resource() -> String {
    index_scope("shared")
}

/// Receipt after a leased shared-index write that still took `index.lock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedIndexWriteReceipt {
    pub holder: String,
    pub resource_id: String,
    pub entry_count: usize,
    pub index_lock_honored: bool,
}

/// Merge `additions` into the shared index under lease + Git `index.lock`.
///
/// Grants exclusive [`SHARED_INDEX_RESOURCE`] (or renews for same holder),
/// reads the existing index if present, deduplicates stage-0 entries by path
/// deterministically (later addition wins), preserves index version and
/// passthrough-safe extensions cleanly, writes via [`Index::write_path`]
/// (exclusive `index.lock` then rename), then releases.
///
/// Concurrent callers without the lease receive [`LeaseError::AlreadyHeld`] and
/// MUST retry — they MUST NOT skip `index.lock`.
pub fn apply_shared_index_entries(
    index_path: &Path,
    leases: &Mutex<LeaseManager>,
    holder: &str,
    ttl: Duration,
    additions: &[IndexEntry],
    hash_kind: OidKind,
) -> Result<SharedIndexWriteReceipt, LeaseError> {
    let resource = shared_index_resource();

    {
        let mut mgr = leases
            .lock()
            .map_err(|_| LeaseError::Pipeline("lease mutex poisoned".into()))?;
        mgr.grant(&resource, holder, ttl)?;
    }

    let apply = (|| {
        let (version, existing_entries, extensions) = if index_path.is_file() {
            let existing = Index::read_path(index_path, hash_kind)
                .map_err(|e| LeaseError::Pipeline(format!("read index: {e}")))?;
            (existing.version, existing.entries, existing.extensions)
        } else {
            (2, Vec::new(), Vec::new())
        };

        // Deterministically deduplicate entries by `(path_bytes, stage)` with
        // later additions taking precedence, keeping stage-0 vs unmerged stages
        // mutually consistent per `gitformat-index`.
        let mut merged: BTreeMap<(Vec<u8>, u16), IndexEntry> = BTreeMap::new();
        for entry in existing_entries {
            merged.insert((entry.path.as_bytes().to_vec(), entry.stage()), entry);
        }
        for entry in additions {
            let key_path = entry.path.as_bytes().to_vec();
            let stage = entry.stage();
            if stage == 0 {
                for conflict_stage in 1..=3u16 {
                    merged.remove(&(key_path.clone(), conflict_stage));
                }
            } else {
                merged.remove(&(key_path.clone(), 0));
            }
            merged.insert((key_path, stage), entry.clone());
        }

        let mut entries: Vec<IndexEntry> = merged.into_values().collect();
        sort_entries(&mut entries);
        let idx = Index {
            version,
            entries,
            extensions,
        };
        let count = idx.entries.len();
        idx.write_path(index_path, hash_kind)
            .map_err(|e| LeaseError::Pipeline(format!("index.lock write: {e}")))?;
        Ok(SharedIndexWriteReceipt {
            holder: holder.to_string(),
            resource_id: resource.clone(),
            entry_count: count,
            index_lock_honored: true,
        })
    })();

    {
        let mut mgr = leases
            .lock()
            .map_err(|_| LeaseError::Pipeline("lease mutex poisoned".into()))?;
        let _ = mgr.release(&resource, holder);
    }

    apply
}

/// Attempt grant without writing — used to prove second holder `AlreadyHeld`.
pub fn try_grant_shared_index(
    leases: &mut LeaseManager,
    holder: &str,
    ttl: Duration,
) -> Result<(), LeaseError> {
    leases.grant(shared_index_resource(), holder, ttl)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_index::IndexExtension;
    use arks_oid::Oid;
    use tempfile::TempDir;

    fn make_entry(path: &str, oid_hex: &str) -> IndexEntry {
        IndexEntry {
            ctime_sec: 1,
            ctime_nsec: 0,
            mtime_sec: 1,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode: 0o100644,
            uid: 0,
            gid: 0,
            size: 0,
            oid: Oid::from_hex(oid_hex).unwrap(),
            flags: 0,
            flags_extended: None,
            path: path.into(),
        }
    }

    #[test]
    fn shared_index_deduplicates_stage0_and_preserves_extensions() {
        let dir = TempDir::new().unwrap();
        let index_path = dir.path().join("index");

        let oid_old = "1111111111111111111111111111111111111111";
        let oid_mid = "2222222222222222222222222222222222222222";
        let oid_new = "3333333333333333333333333333333333333333";
        let oid_other = "4444444444444444444444444444444444444444";

        // Seed existing index with a stage-0 entry and a passthrough-safe REUC extension.
        let reuc_ext = IndexExtension {
            signature: *b"REUC",
            data: b"resolve-undo-payload".to_vec(),
        };
        let initial = Index {
            version: 3,
            entries: vec![make_entry("a.txt", oid_old)],
            extensions: vec![reuc_ext.clone()],
        };
        initial.write_path(&index_path, OidKind::Sha1).unwrap();

        let leases = Mutex::new(LeaseManager::new());
        // Supply duplicate stage-0 additions for `a.txt` plus a new `b.txt`.
        let receipt = apply_shared_index_entries(
            &index_path,
            &leases,
            "writer-1",
            Duration::from_secs(30),
            &[
                make_entry("a.txt", oid_mid),
                make_entry("b.txt", oid_other),
                make_entry("a.txt", oid_new),
            ],
            OidKind::Sha1,
        )
        .unwrap();

        assert_eq!(receipt.entry_count, 2);
        let reread = Index::read_path(&index_path, OidKind::Sha1).unwrap();
        assert_eq!(reread.version, 3);
        assert_eq!(reread.entries.len(), 2);
        assert_eq!(reread.entries[0].path, "a.txt");
        assert_eq!(reread.entries[0].oid.to_hex(), oid_new);
        assert_eq!(reread.entries[1].path, "b.txt");
        assert_eq!(reread.entries[1].oid.to_hex(), oid_other);
        assert_eq!(reread.extensions, vec![reuc_ext]);
    }
}
