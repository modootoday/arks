//! Carry the user's staging across an operation that moves `HEAD` and
//! re-syncs the index to the new `HEAD` tree (#907).
//!
//! An index entry that differs from the old `HEAD` tree is the user's staging
//! (`git add`, `git add -p`, `git rm --cached`). [`UserStaging::capture`]
//! records those entries before the sync and [`UserStaging::restore`] puts
//! them back afterwards.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.4 item 2.

use crate::error::{CliError, CliResult};
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::{Commit, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};

type TreeEntry = (u32, Oid);

/// Staged entries and staged deletions relative to the old `HEAD` tree.
#[derive(Default)]
pub struct UserStaging {
    /// Nobody else writes the index between [`Self::capture`] and the end of [`Self::restore`].
    lock: Option<arks_index::IndexLockGuard>,
    old_tree: BTreeMap<String, TreeEntry>,
    entries: Vec<IndexEntry>,
    deletions: Vec<String>,
}

fn mode_u32(mode: TreeMode) -> u32 {
    match mode {
        TreeMode::Gitlink => 0o160000,
        TreeMode::Symlink => 0o120000,
        TreeMode::Executable => 0o100755,
        TreeMode::File | TreeMode::Tree => 0o100644,
    }
}

fn flat_tree_of_commit(repo: &Repository, commit: &Oid) -> CliResult<BTreeMap<String, TreeEntry>> {
    let raw = repo.get_object(commit)?;
    let tree = Commit::decode(&raw.payload)
        .map_err(|e| CliError::Msg(format!("decode commit {}: {e}", commit.to_hex())))?
        .tree;
    let flat = super::flatten_tree_local(repo, repo.oid_kind(), tree)?;
    Ok(flat
        .into_iter()
        .map(|(path, (mode, oid))| (path, (mode_u32(mode), oid)))
        .collect())
}

impl UserStaging {
    /// Record what the index stages against `old_head`. Nothing is recorded
    /// when there is no old `HEAD` or no readable index.
    pub fn capture(repo: &Repository, old_head: Option<&Oid>) -> CliResult<Self> {
        if repo.is_bare() {
            return Ok(Self::default());
        }
        let (lock, index) = arks_kinetic::lock_and_read_index(&repo.index_path(), repo.oid_kind())?;
        let nothing = |lock| Self {
            lock: Some(lock),
            ..Self::default()
        };
        let (Some(old_head), Some(index)) = (old_head, index) else {
            return Ok(nothing(lock));
        };
        let old_tree = flat_tree_of_commit(repo, old_head)?;
        let mut present: BTreeSet<&str> = BTreeSet::new();
        let mut entries = Vec::new();
        for entry in index.entries.iter().filter(|e| e.stage() == 0) {
            present.insert(entry.path.as_str());
            if old_tree.get(&entry.path) != Some(&(entry.mode, entry.oid)) {
                entries.push(entry.clone());
            }
        }
        let deletions = old_tree
            .keys()
            .filter(|path| !present.contains(path.as_str()))
            .cloned()
            .collect();
        Ok(Self {
            lock: Some(lock),
            old_tree,
            entries,
            deletions,
        })
    }

    /// [`Self::capture`], but only what was staged since this command began. The earlier staging
    /// is part of what the command itself has worked on.
    pub fn capture_since_the_start(repo: &Repository, old_head: Option<&Oid>) -> CliResult<Self> {
        if repo.is_bare() {
            return Ok(Self::default());
        }
        let (path, kind) = (repo.index_path(), repo.oid_kind());
        let (lock, _) = arks_kinetic::lock_and_read_index(&path, kind)?;
        let Some(before) = arks_kinetic::index_before_a_change(&path, kind) else {
            return Ok(Self {
                lock: Some(lock),
                ..Self::default()
            });
        };
        let mut staging = Self::capture(repo, old_head)?;
        staging.lock = Some(lock);
        let before: BTreeMap<&str, TreeEntry> = before
            .entries
            .iter()
            .filter(|e| e.stage() == 0)
            .map(|e| (e.path.as_str(), (e.mode, e.oid)))
            .collect();
        staging
            .entries
            .retain(|e| before.get(e.path.as_str()) != Some(&(e.mode, e.oid)));
        staging
            .deletions
            .retain(|path| before.contains_key(path.as_str()));
        Ok(staging)
    }

    /// Put the recorded staging back into the index, which now matches
    /// `new_head`. Returns the staged paths that `new_head` also changed.
    pub fn restore(self, repo: &Repository, new_head: &Oid) -> CliResult<Vec<String>> {
        if self.entries.is_empty() && self.deletions.is_empty() {
            return Ok(Vec::new());
        }
        let index_path = repo.index_path();
        let _lock = &self.lock;
        let mut index = Index::read_path(&index_path, repo.oid_kind())
            .map_err(|e| CliError::Msg(format!("read index: {e}")))?;
        let new_tree = flat_tree_of_commit(repo, new_head)?;
        let moved = |path: &str| self.old_tree.get(path) != new_tree.get(path);

        // Blobs the old `HEAD` tree had at any path: a staged entry holding
        // one of them (as after `git mv`) carries nothing of the user's own.
        let old_blobs: std::collections::HashSet<&Oid> =
            self.old_tree.values().map(|(_, oid)| oid).collect();
        let work = crate::util::work_tree(repo).ok();
        let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
        // #996: the work tree already has the new `HEAD` content for `path`.
        let worktree_is = |path: &str, want: Option<&TreeEntry>| -> bool {
            let (Some(work), Some((mode, oid))) = (work.as_ref(), want) else {
                return false;
            };
            let abs = work.join(path);
            let Ok(meta) = std::fs::symlink_metadata(&abs) else {
                return false;
            };
            if !meta.is_file() || *mode == 0o120000 {
                return false;
            }
            std::fs::read(&abs).ok().and_then(|raw| {
                eol_cfg
                    .worktree_blob_oid(repo, work, path, Some(oid), &raw)
                    .ok()
            }) == Some(*oid)
        };

        let mut overlapped: Vec<String> = Vec::new();
        let mut restored: Vec<IndexEntry> = Vec::new();
        for entry in &self.entries {
            if new_tree.get(&entry.path) == Some(&(entry.mode, entry.oid)) {
                continue;
            }
            if moved(&entry.path)
                && old_blobs.contains(&entry.oid)
                && worktree_is(&entry.path, new_tree.get(&entry.path))
            {
                // Stale: the index follows the new `HEAD`.
                continue;
            }
            let mut entry = entry.clone();
            if moved(&entry.path) {
                overlapped.push(entry.path.clone());
                // The file was rewritten: force a content comparison.
                entry.ctime_sec = 0;
                entry.ctime_nsec = 0;
                entry.mtime_sec = 0;
                entry.mtime_nsec = 0;
                entry.size = 0;
            }
            restored.push(entry);
        }
        for path in &self.deletions {
            if new_tree.contains_key(path) && moved(path) {
                overlapped.push(path.clone());
            }
        }
        if restored.is_empty() && self.deletions.iter().all(|p| !new_tree.contains_key(p)) {
            return Ok(overlapped);
        }

        let restored_paths: BTreeSet<&str> = restored.iter().map(|e| e.path.as_str()).collect();
        let deleted: BTreeSet<&str> = self.deletions.iter().map(String::as_str).collect();
        index.entries.retain(|e| {
            e.stage() != 0
                || (!restored_paths.contains(e.path.as_str()) && !deleted.contains(e.path.as_str()))
        });
        index.entries.append(&mut restored);
        sort_entries(&mut index.entries);
        if index.entries.iter().any(|e| e.flags_extended.is_some()) && index.version < 3 {
            index.version = 3;
        }
        crate::util::write_index(repo, &index)?;
        arks_kinetic::note_index(&index_path);
        overlapped.sort();
        overlapped.dedup();
        Ok(overlapped)
    }
}

/// Keep other commands from writing the index. Taken before the first file or branch moves: a lock
/// that stays ends the command there.
pub fn hold_index(repo: &Repository) -> CliResult<Option<arks_index::IndexLockGuard>> {
    if repo.is_bare() {
        return Ok(None);
    }
    let (lock, _) = arks_kinetic::lock_and_read_index(&repo.index_path(), repo.oid_kind())?;
    Ok(Some(lock))
}
