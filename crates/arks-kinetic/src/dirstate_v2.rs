//! `K-Scale` Tier 3: Hierarchical Directory Merkle Cache (`dirstate-v2`) for
//! `O(changed files)` status & incremental working-copy scanning.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §6.1.
//!
//! Each directory node stores:
//! - Cached file stat metadata (`size`, `mtime_ns`, `content_sha256`)
//! - A deterministic Merkle hash aggregating its immediate files and child directory Merkle hashes.
//!
//! When an OS FS-Watcher supplies `dirty_dirs`, `scan_incremental` ONLY inspects those
//! directories and recomputes Merkle hashes along their ancestor chains — skipping 100%
//! of untouched subtrees in `O(changed)`!

use crate::atomic::{sha256_hex, write_atomic};
use crate::error::KineticError;
use crate::format::{ensure_kinetic_layout, workspaces_dir};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// Cached file stat + content digest entry inside a `DirMerkleNode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStatRecord {
    pub size: u64,
    pub mtime_ns: u128,
    pub sha256: String,
    pub executable: bool,
}

/// Hierarchical Merkle tree node representing one working-tree directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirMerkleNode {
    pub dir_mtime_ns: u128,
    pub merkle_hash: String,
    pub files: BTreeMap<String, FileStatRecord>,
    pub subdirs: BTreeMap<String, DirMerkleNode>,
}

impl DirMerkleNode {
    /// Recompute this directory's Merkle hash from its sorted files + child directory hashes.
    pub fn recompute_merkle(&mut self) {
        let mut buf = String::new();
        for (name, rec) in &self.files {
            buf.push_str("F:");
            buf.push_str(name);
            buf.push(':');
            buf.push_str(&rec.sha256);
            buf.push(':');
            buf.push(if rec.executable { 'x' } else { 'f' });
            buf.push('\n');
        }
        for (name, sub) in &self.subdirs {
            buf.push_str("D:");
            buf.push_str(name);
            buf.push(':');
            buf.push_str(&sub.merkle_hash);
            buf.push('\n');
        }
        self.merkle_hash = sha256_hex(buf.as_bytes());
    }

    /// Count total cached files across this subtree.
    pub fn file_count(&self) -> usize {
        self.files.len() + self.subdirs.values().map(Self::file_count).sum::<usize>()
    }
}

/// Summary of an incremental Merkle `dirstate-v2` scan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirstateScanReport {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
    /// Number of directories physically opened/read on disk during this scan.
    pub dirs_inspected: usize,
    /// Number of files whose contents were hashed on disk during this scan.
    pub files_hashed: usize,
    pub root_merkle_hash: String,
}

/// Persistent Tier 3 hierarchical Merkle `dirstate-v2` index.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DirstateV2 {
    pub version: u32,
    pub root: DirMerkleNode,
}

impl DirstateV2 {
    pub const FORMAT_VERSION: u32 = 2;

    /// Build a fresh `DirstateV2` by scanning `work_tree` once.
    pub fn build_full(work_tree: &Path) -> Result<(Self, DirstateScanReport), KineticError> {
        let mut ds = Self {
            version: Self::FORMAT_VERSION,
            root: DirMerkleNode::default(),
        };
        let report = ds.scan_incremental(work_tree, None)?;
        Ok((ds, report))
    }

    /// Persist atomically to `.git/arks/kinetic/workspaces/<ws_id>.dirstate.json`.
    pub fn save(&self, common_dir: &Path, workspace_id: &str) -> Result<(), KineticError> {
        ensure_kinetic_layout(common_dir)?;
        let path = workspaces_dir(common_dir).join(format!("{workspace_id}.dirstate.json"));
        let bytes = serde_json::to_vec(self)?;
        write_atomic(&path, &bytes)
    }

    /// Load cached `DirstateV2` for `workspace_id` if present.
    pub fn load(common_dir: &Path, workspace_id: &str) -> Result<Option<Self>, KineticError> {
        let path = workspaces_dir(common_dir).join(format!("{workspace_id}.dirstate.json"));
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// Incrementally update the Merkle tree.
    ///
    /// - When `dirty_dir_hints` is `Some(hints)` (supplied by an OS FS-watcher), ONLY the
    ///   hinted directories are read from disk (`O(changed files)` — untouched sibling
    ///   subtrees have `0` syscalls!).
    /// - When `dirty_dir_hints` is `None`, walks directories and skips re-hashing any file
    ///   whose `(size, mtime_ns)` matches the cached stat record.
    pub fn scan_incremental(
        &mut self,
        work_tree: &Path,
        dirty_dir_hints: Option<&[String]>,
    ) -> Result<DirstateScanReport, KineticError> {
        let mut report = DirstateScanReport::default();

        if let Some(hints) = dirty_dir_hints {
            let mut norm_hints: BTreeSet<String> = BTreeSet::new();
            for h in hints {
                let clean = h.replace('\\', "/").trim_matches('/').to_string();
                norm_hints.insert(clean);
            }
            for dir_rel in norm_hints {
                rescan_targeted_dir(work_tree, &dir_rel, &mut self.root, &mut report)?;
            }
            report.added.sort();
            report.modified.sort();
            report.deleted.sort();
            report.root_merkle_hash = self.root.merkle_hash.clone();
            return Ok(report);
        }

        scan_dir_full(work_tree, "", &mut self.root, &mut report)?;
        report.added.sort();
        report.modified.sort();
        report.deleted.sort();
        report.root_merkle_hash = self.root.merkle_hash.clone();
        Ok(report)
    }
}

fn rescan_targeted_dir(
    work_tree: &Path,
    dir_rel: &str,
    root: &mut DirMerkleNode,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    let segs: Vec<&str> = if dir_rel.is_empty() {
        Vec::new()
    } else {
        dir_rel.split('/').filter(|s| !s.is_empty()).collect()
    };
    rescan_targeted_rec(work_tree, &segs, 0, "", root, report)
}

fn rescan_targeted_rec(
    work_tree: &Path,
    segs: &[&str],
    depth: usize,
    prefix: &str,
    node: &mut DirMerkleNode,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    if depth == segs.len() {
        let abs_dir = if prefix.is_empty() {
            work_tree.to_path_buf()
        } else {
            work_tree.join(prefix)
        };
        rescan_single_dir_level(&abs_dir, prefix, node, report)?;
        node.recompute_merkle();
        return Ok(());
    }
    let next_seg = segs[depth];
    let next_prefix = if prefix.is_empty() {
        next_seg.to_string()
    } else {
        format!("{prefix}/{next_seg}")
    };
    let abs_next = work_tree.join(&next_prefix);
    if !abs_next.is_dir() {
        if let Some(removed) = node.subdirs.remove(next_seg) {
            collect_deleted_paths(&next_prefix, &removed, &mut report.deleted);
        }
        node.recompute_merkle();
        return Ok(());
    }
    let child = node.subdirs.entry(next_seg.to_string()).or_default();
    rescan_targeted_rec(work_tree, segs, depth + 1, &next_prefix, child, report)?;
    if child.files.is_empty() && child.subdirs.is_empty() {
        node.subdirs.remove(next_seg);
    }
    node.recompute_merkle();
    Ok(())
}

/// Rescan ONLY the immediate entries of `abs_dir` (never descending into untouched child dirs!).
fn rescan_single_dir_level(
    abs_dir: &Path,
    prefix: &str,
    node: &mut DirMerkleNode,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    if !abs_dir.is_dir() {
        collect_deleted_paths(prefix, node, &mut report.deleted);
        node.files.clear();
        node.subdirs.clear();
        return Ok(());
    }
    report.dirs_inspected += 1;
    node.dir_mtime_ns = mtime_ns(&fs::metadata(abs_dir)?);

    let mut seen_files: BTreeSet<String> = BTreeSet::new();
    let mut seen_dirs: BTreeSet<String> = BTreeSet::new();

    for entry in fs::read_dir(abs_dir)? {
        let entry = entry?;
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname == ".git" {
            continue;
        }
        let full = entry.path();
        let meta = fs::symlink_metadata(&full)?;
        if meta.file_type().is_dir() {
            seen_dirs.insert(fname);
            continue;
        }
        if !meta.file_type().is_file() {
            continue;
        }
        seen_files.insert(fname.clone());
        let rel_file = if prefix.is_empty() {
            fname.clone()
        } else {
            format!("{prefix}/{fname}")
        };
        update_file_entry(&full, &rel_file, &fname, &meta, node, report)?;
    }

    let removed_files: Vec<String> = node
        .files
        .keys()
        .filter(|k| !seen_files.contains(*k))
        .cloned()
        .collect();
    for rf in removed_files {
        node.files.remove(&rf);
        let rel = if prefix.is_empty() {
            rf
        } else {
            format!("{prefix}/{rf}")
        };
        report.deleted.push(rel);
    }

    let removed_dirs: Vec<String> = node
        .subdirs
        .keys()
        .filter(|k| !seen_dirs.contains(*k))
        .cloned()
        .collect();
    for rd in removed_dirs {
        if let Some(sub) = node.subdirs.remove(&rd) {
            let sub_prefix = if prefix.is_empty() {
                rd
            } else {
                format!("{prefix}/{rd}")
            };
            collect_deleted_paths(&sub_prefix, &sub, &mut report.deleted);
        }
    }
    Ok(())
}

fn scan_dir_full(
    abs_dir: &Path,
    prefix: &str,
    node: &mut DirMerkleNode,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    report.dirs_inspected += 1;
    node.dir_mtime_ns = mtime_ns(&fs::metadata(abs_dir)?);

    let mut seen_files: BTreeSet<String> = BTreeSet::new();
    let mut seen_dirs: BTreeSet<String> = BTreeSet::new();
    let mut entries: Vec<_> = fs::read_dir(abs_dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname == ".git" {
            continue;
        }
        let full = entry.path();
        let meta = fs::symlink_metadata(&full)?;
        let rel = if prefix.is_empty() {
            fname.clone()
        } else {
            format!("{prefix}/{fname}")
        };
        if meta.file_type().is_dir() {
            seen_dirs.insert(fname.clone());
            let child = node.subdirs.entry(fname).or_default();
            scan_dir_full(&full, &rel, child, report)?;
        } else if meta.file_type().is_file() {
            seen_files.insert(fname.clone());
            update_file_entry(&full, &rel, &fname, &meta, node, report)?;
        }
    }

    let removed_files: Vec<String> = node
        .files
        .keys()
        .filter(|k| !seen_files.contains(*k))
        .cloned()
        .collect();
    for rf in removed_files {
        node.files.remove(&rf);
        let rel = if prefix.is_empty() {
            rf
        } else {
            format!("{prefix}/{rf}")
        };
        report.deleted.push(rel);
    }

    let removed_dirs: Vec<String> = node
        .subdirs
        .keys()
        .filter(|k| !seen_dirs.contains(*k))
        .cloned()
        .collect();
    for rd in removed_dirs {
        if let Some(sub) = node.subdirs.remove(&rd) {
            let sub_prefix = if prefix.is_empty() {
                rd
            } else {
                format!("{prefix}/{rd}")
            };
            collect_deleted_paths(&sub_prefix, &sub, &mut report.deleted);
        }
    }

    node.recompute_merkle();
    Ok(())
}

fn update_file_entry(
    full: &Path,
    rel_file: &str,
    fname: &str,
    meta: &fs::Metadata,
    node: &mut DirMerkleNode,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    let size = meta.len();
    let mt = mtime_ns(meta);
    let exec = is_executable(meta);

    if let Some(existing) = node.files.get(fname) {
        if existing.size == size && existing.mtime_ns == mt && existing.executable == exec {
            return Ok(());
        }
        let bytes = fs::read(full)?;
        report.files_hashed += 1;
        let digest = sha256_hex(&bytes);
        let changed = digest != existing.sha256 || exec != existing.executable;
        node.files.insert(
            fname.to_string(),
            FileStatRecord {
                size,
                mtime_ns: mt,
                sha256: digest,
                executable: exec,
            },
        );
        if changed {
            report.modified.push(rel_file.to_string());
        }
    } else {
        let bytes = fs::read(full)?;
        report.files_hashed += 1;
        let digest = sha256_hex(&bytes);
        node.files.insert(
            fname.to_string(),
            FileStatRecord {
                size,
                mtime_ns: mt,
                sha256: digest,
                executable: exec,
            },
        );
        report.added.push(rel_file.to_string());
    }
    Ok(())
}

fn collect_deleted_paths(prefix: &str, node: &DirMerkleNode, out: &mut Vec<String>) {
    for fname in node.files.keys() {
        let rel = if prefix.is_empty() {
            fname.clone()
        } else {
            format!("{prefix}/{fname}")
        };
        out.push(rel);
    }
    for (dname, sub) in &node.subdirs {
        let sub_prefix = if prefix.is_empty() {
            dname.clone()
        } else {
            format!("{prefix}/{dname}")
        };
        collect_deleted_paths(&sub_prefix, sub, out);
    }
}

fn mtime_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}
