//! `K-Scale` Tier 3: Hierarchical Directory Merkle Cache (`dirstate-v2`) for
//! `O(changed files)` status & incremental working-copy scanning.
//!
//! Specs:
//! - `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §6.1
//! - `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` §3 (Gate `G56`)
//!
//! Each directory node stores:
//! - Cached full stat identity (`size`, `mtime_ns`, `ctime_ns`, `ino`, `dev`, `kind`,
//!   `executable`, `sha256`) distinguishing `Regular`, `Symlink` (`120000`), and `Gitlink` (`160000`).
//! - A deterministic Merkle hash aggregating its immediate entries (encoding kind, mode, name,
//!   and digest) and child directory Merkle hashes.
//!
//! Racy-git smudge guard:
//! - `DirstateV2` captures `scan_ts_ns` prior to reading the filesystem alongside a configurable
//!   `racy_window_ns` (default 25 ms, covering Windows NTFS 15.6 ms and Linux coarse clock ticks).
//! - Any entry whose `mtime_ns` or `ctime_ns` falls within `[scan_ts_ns - racy_window_ns, +inf)`
//!   (or after a backward system-clock jump) is treated as racy/smudged and re-hashed instead of
//!   trusting cached stat metadata.
//!
//! When an OS FS-Watcher supplies `dirty_dir_hints`, `scan_incremental` ONLY inspects those
//! directories (plus any brand-new nested subtrees) and recomputes Merkle hashes along their
//! ancestor chains — skipping 100% of untouched subtrees in `O(changed)`.

use crate::atomic::{sha256_hex, write_atomic};
use crate::error::KineticError;
use crate::format::{ensure_kinetic_layout, workspaces_dir};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Entry classification stored in a [`FileStatRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DirstateEntryKind {
    /// Regular file (`100644` / `100755`).
    #[default]
    Regular,
    /// Symbolic link (`120000`), hashed over its raw link target bytes without dereferencing.
    Symlink,
    /// Nested Git repository / submodule boundary (`160000`), tracked by submodule `HEAD`
    /// without recursing into its working tree.
    Gitlink,
}

/// Cached full stat identity + content digest entry inside a [`DirMerkleNode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStatRecord {
    pub size: u64,
    pub mtime_ns: u128,
    #[serde(default)]
    pub ctime_ns: u128,
    #[serde(default)]
    pub ino: u64,
    #[serde(default)]
    pub dev: u64,
    #[serde(default)]
    pub kind: DirstateEntryKind,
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
    /// Recompute this directory's Merkle hash from its sorted entries + child directory hashes.
    ///
    /// Encodes entry kind (`F` regular, `L` symlink, `G` gitlink), name, digest, and executable
    /// bit so any kind, mode, or content transition strictly changes `merkle_hash`.
    pub fn recompute_merkle(&mut self) {
        let mut buf = String::new();
        for (name, rec) in &self.files {
            let kind_tag = match rec.kind {
                DirstateEntryKind::Regular => "F",
                DirstateEntryKind::Symlink => "L",
                DirstateEntryKind::Gitlink => "G",
            };
            buf.push_str(kind_tag);
            buf.push(':');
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

    /// Count total cached file/symlink/gitlink entries across this subtree.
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
    /// Number of entries whose contents/targets/HEAD markers were hashed on disk during this scan.
    pub files_hashed: usize,
    pub root_merkle_hash: String,
}

fn default_racy_window_ns() -> u128 {
    DirstateV2::DEFAULT_RACY_WINDOW_NS
}

/// Persistent Tier 3 hierarchical Merkle `dirstate-v2` index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirstateV2 {
    pub version: u32,
    #[serde(default)]
    pub scan_ts_ns: u128,
    #[serde(default = "default_racy_window_ns")]
    pub racy_window_ns: u128,
    pub root: DirMerkleNode,
}

impl Default for DirstateV2 {
    fn default() -> Self {
        Self {
            version: Self::FORMAT_VERSION,
            scan_ts_ns: 0,
            racy_window_ns: Self::DEFAULT_RACY_WINDOW_NS,
            root: DirMerkleNode::default(),
        }
    }
}

impl DirstateV2 {
    /// Current on-disk dirstate schema version (v3: full stat identity + racy-git + special entries).
    pub const FORMAT_VERSION: u32 = 3;

    /// Default racy-git safety window: 25 ms (covers Windows NTFS 15.6 ms and Linux coarse clock ticks).
    pub const DEFAULT_RACY_WINDOW_NS: u128 = 25_000_000;

    /// Build a fresh `DirstateV2` by scanning `work_tree` once.
    pub fn build_full(work_tree: &Path) -> Result<(Self, DirstateScanReport), KineticError> {
        let mut ds = Self {
            version: Self::FORMAT_VERSION,
            scan_ts_ns: 0,
            racy_window_ns: Self::DEFAULT_RACY_WINDOW_NS,
            root: DirMerkleNode::default(),
        };
        let report = ds.scan_incremental(work_tree, None)?;
        Ok((ds, report))
    }

    /// Override the racy-git safety window in nanoseconds.
    pub fn with_racy_window_ns(mut self, window_ns: u128) -> Self {
        self.racy_window_ns = window_ns;
        self
    }

    /// Flatten all cached entries (`Regular`, `Symlink`, and `Gitlink`) into a deterministic
    /// sorted map of repository-relative forward-slash paths to [`FileStatRecord`].
    pub fn flattened_entries(&self) -> BTreeMap<String, FileStatRecord> {
        let mut out = BTreeMap::new();
        collect_flattened_entries("", &self.root, &mut out);
        out
    }

    /// Persist atomically to `.git/arks/kinetic/workspaces/<ws_id>.dirstate.json`.
    pub fn save(&self, common_dir: &Path, workspace_id: &str) -> Result<(), KineticError> {
        ensure_kinetic_layout(common_dir)?;
        let path = workspaces_dir(common_dir).join(format!("{workspace_id}.dirstate.json"));
        let bytes = serde_json::to_vec(self)?;
        write_atomic(&path, &bytes)
    }

    /// Load cached `DirstateV2` for `workspace_id` if present.
    ///
    /// Rejects corrupt JSON and unsupported future format versions fail-closed.
    pub fn load(common_dir: &Path, workspace_id: &str) -> Result<Option<Self>, KineticError> {
        let path = workspaces_dir(common_dir).join(format!("{workspace_id}.dirstate.json"));
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        let ds: Self = serde_json::from_slice(&bytes)?;
        if ds.version > Self::FORMAT_VERSION {
            return Err(KineticError::InvalidFormat(format!(
                "unsupported dirstate-v2 format version {} (max supported {})",
                ds.version,
                Self::FORMAT_VERSION
            )));
        }
        Ok(Some(ds))
    }

    /// Incrementally update the Merkle tree.
    ///
    /// - When `dirty_dir_hints` is `Some(hints)` (supplied by an OS FS-watcher), ONLY the
    ///   hinted directories (and any newly created nested subtrees) are read from disk
    ///   (`O(changed files)` — untouched sibling subtrees have `0` syscalls).
    /// - When `dirty_dir_hints` is `None`, walks the entire tree and skips re-hashing any
    ///   entry whose full stat identity matches AND is strictly outside the racy-git safety
    ///   window of both the previous and current scan timestamps.
    pub fn scan_incremental(
        &mut self,
        work_tree: &Path,
        dirty_dir_hints: Option<&[String]>,
    ) -> Result<DirstateScanReport, KineticError> {
        let current_scan_ts_ns = now_ns();
        let mut ctx = ScanCtx {
            prev_scan_ts_ns: self.scan_ts_ns,
            current_scan_ts_ns,
            racy_window_ns: self.racy_window_ns,
            force_rehash_legacy: self.version != Self::FORMAT_VERSION,
            full_scanned_dirs: BTreeSet::new(),
            resolved_non_dirs: BTreeSet::new(),
        };
        let mut report = DirstateScanReport::default();

        if let Some(hints) = dirty_dir_hints {
            let mut norm_hints: BTreeSet<String> = BTreeSet::new();
            for h in hints {
                norm_hints.insert(normalize_dir_hint(h));
            }
            for dir_rel in norm_hints {
                if ctx.is_covered(&dir_rel) {
                    continue;
                }
                rescan_targeted_dir(work_tree, &dir_rel, &mut self.root, &mut ctx, &mut report)?;
            }
            // Preserve the global full-scan watermark and schema upgrade boundary:
            // - Legacy format versions remain un-upgraded with `scan_ts_ns = 0` until a full
            //   scan upgrades every subtree with full stat identity.
            // - A backward system-clock jump invalidates the global watermark (`scan_ts_ns = 0`)
            //   so unvisited subtrees are forced to re-hash on the next full scan.
            // - An already-zero `scan_ts_ns` remains `0` until a full scan completes.
            if self.version != Self::FORMAT_VERSION
                || (self.scan_ts_ns != 0 && current_scan_ts_ns < self.scan_ts_ns)
            {
                self.scan_ts_ns = 0;
            }
            finalize_report(&self.root, &mut report);
            return Ok(report);
        }

        scan_dir_full(work_tree, "", &mut self.root, &mut ctx, &mut report)?;
        self.scan_ts_ns = current_scan_ts_ns;
        self.version = Self::FORMAT_VERSION;
        finalize_report(&self.root, &mut report);
        Ok(report)
    }
}

struct ScanCtx {
    prev_scan_ts_ns: u128,
    current_scan_ts_ns: u128,
    racy_window_ns: u128,
    force_rehash_legacy: bool,
    full_scanned_dirs: BTreeSet<String>,
    resolved_non_dirs: BTreeSet<String>,
}

impl ScanCtx {
    fn mark_full_scanned(&mut self, rel: &str) {
        if !rel.is_empty() {
            self.full_scanned_dirs.insert(rel.to_string());
        }
    }

    fn mark_resolved_non_dir(&mut self, rel: &str) {
        if !rel.is_empty() {
            self.resolved_non_dirs.insert(rel.to_string());
        }
    }

    fn is_covered(&self, dir_rel: &str) -> bool {
        if dir_rel.is_empty() {
            return false;
        }
        Self::has_ancestor_or_self(&self.full_scanned_dirs, dir_rel)
            || Self::has_ancestor_or_self(&self.resolved_non_dirs, dir_rel)
    }

    fn has_ancestor_or_self(set: &BTreeSet<String>, rel: &str) -> bool {
        if set.contains(rel) {
            return true;
        }
        let mut cur = rel;
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if set.contains(parent) {
                return true;
            }
            cur = parent;
        }
        false
    }

    fn is_stat_racy(&self, mt: u128, ct: u128) -> bool {
        if self.force_rehash_legacy || self.prev_scan_ts_ns == 0 || mt == 0 {
            return true;
        }
        if self.current_scan_ts_ns < self.prev_scan_ts_ns {
            return true;
        }
        let prev_cutoff = self.prev_scan_ts_ns.saturating_sub(self.racy_window_ns);
        let curr_cutoff = self.current_scan_ts_ns.saturating_sub(self.racy_window_ns);
        if mt >= prev_cutoff || mt >= curr_cutoff {
            return true;
        }
        if ct != 0 && (ct >= prev_cutoff || ct >= curr_cutoff) {
            return true;
        }
        false
    }
}

enum EntryClass {
    RegularDir,
    RegularFile(fs::Metadata),
    Symlink(fs::Metadata),
    Gitlink(fs::Metadata),
    Absent,
    Other,
}

fn classify_path(path: &Path) -> Result<EntryClass, KineticError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(EntryClass::Absent),
        Err(err) => return Err(err.into()),
    };
    Ok(classify_metadata(path, meta))
}

fn classify_metadata(path: &Path, meta: fs::Metadata) -> EntryClass {
    let ft = meta.file_type();
    if ft.is_symlink() {
        EntryClass::Symlink(meta)
    } else if ft.is_dir() {
        if is_nested_git_repo(path) {
            EntryClass::Gitlink(meta)
        } else {
            EntryClass::RegularDir
        }
    } else if ft.is_file() {
        EntryClass::RegularFile(meta)
    } else {
        EntryClass::Other
    }
}

fn finalize_report(root: &DirMerkleNode, report: &mut DirstateScanReport) {
    report.added.sort();
    report.added.dedup();
    report.modified.sort();
    report.modified.dedup();
    report.deleted.sort();
    report.deleted.dedup();
    report.root_merkle_hash = root.merkle_hash.clone();
}

fn normalize_dir_hint(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn join_rel(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// Join a slash-separated relative path onto `base` segment-by-segment so Windows verbatim
/// `\\?\` paths never receive unnormalized forward slashes or literal `..` components.
fn join_rel_normalized(base: &Path, rel: &str) -> PathBuf {
    use std::path::Component;

    let mut out = base.to_path_buf();
    for seg in rel.split(['/', '\\']) {
        match seg {
            "" | "." => continue,
            ".." => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root()
                    && !matches!(out.components().next(), Some(Component::Prefix(_)))
                {
                    out.push("..");
                }
            }
            normal => out.push(normal),
        }
    }
    out
}

fn collect_flattened_entries(
    prefix: &str,
    node: &DirMerkleNode,
    out: &mut BTreeMap<String, FileStatRecord>,
) {
    for (fname, rec) in &node.files {
        out.insert(join_rel(prefix, fname), rec.clone());
    }
    for (dname, sub) in &node.subdirs {
        let sub_prefix = join_rel(prefix, dname);
        collect_flattened_entries(&sub_prefix, sub, out);
    }
}

fn rescan_targeted_dir(
    work_tree: &Path,
    dir_rel: &str,
    root: &mut DirMerkleNode,
    ctx: &mut ScanCtx,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    let segs: Vec<&str> = if dir_rel.is_empty() {
        Vec::new()
    } else {
        dir_rel.split('/').filter(|s| !s.is_empty()).collect()
    };
    rescan_targeted_rec(work_tree, &segs, 0, "", root, ctx, report)
}

fn rescan_targeted_rec(
    work_tree: &Path,
    segs: &[&str],
    depth: usize,
    prefix: &str,
    node: &mut DirMerkleNode,
    ctx: &mut ScanCtx,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    if depth == segs.len() {
        let abs_dir = join_rel_normalized(work_tree, prefix);
        rescan_single_dir_level(&abs_dir, prefix, node, ctx, report)?;
        node.recompute_merkle();
        return Ok(());
    }

    let next_seg = segs[depth];
    if next_seg == ".git" {
        return Ok(());
    }
    let next_prefix = join_rel(prefix, next_seg);
    let abs_next = join_rel_normalized(work_tree, &next_prefix);

    match classify_path(&abs_next)? {
        EntryClass::RegularDir => {
            if node.files.remove(next_seg).is_some() {
                report.deleted.push(next_prefix.clone());
            }
            if let Some(child) = node.subdirs.get_mut(next_seg) {
                rescan_targeted_rec(work_tree, segs, depth + 1, &next_prefix, child, ctx, report)?;
                if child.files.is_empty() && child.subdirs.is_empty() {
                    node.subdirs.remove(next_seg);
                }
            } else {
                // Brand-new directory subtree (or transitioned from file/symlink/gitlink):
                // scan the full new subtree so nested files are never silently missed.
                let mut child = DirMerkleNode::default();
                scan_dir_full(&abs_next, &next_prefix, &mut child, ctx, report)?;
                ctx.mark_full_scanned(&next_prefix);
                if !child.files.is_empty() || !child.subdirs.is_empty() {
                    node.subdirs.insert(next_seg.to_string(), child);
                }
            }
            node.recompute_merkle();
            Ok(())
        }
        EntryClass::RegularFile(meta) => {
            if let Some(removed) = node.subdirs.remove(next_seg) {
                collect_deleted_paths(&next_prefix, &removed, &mut report.deleted);
            }
            update_regular_file_entry(&abs_next, &next_prefix, next_seg, &meta, node, ctx, report)?;
            ctx.mark_resolved_non_dir(&next_prefix);
            node.recompute_merkle();
            Ok(())
        }
        EntryClass::Symlink(meta) => {
            if let Some(removed) = node.subdirs.remove(next_seg) {
                collect_deleted_paths(&next_prefix, &removed, &mut report.deleted);
            }
            update_symlink_entry(&abs_next, &next_prefix, next_seg, &meta, node, ctx, report)?;
            ctx.mark_resolved_non_dir(&next_prefix);
            node.recompute_merkle();
            Ok(())
        }
        EntryClass::Gitlink(meta) => {
            if let Some(removed) = node.subdirs.remove(next_seg) {
                collect_deleted_paths(&next_prefix, &removed, &mut report.deleted);
            }
            update_gitlink_entry(&abs_next, &next_prefix, next_seg, &meta, node, report)?;
            ctx.mark_resolved_non_dir(&next_prefix);
            node.recompute_merkle();
            Ok(())
        }
        EntryClass::Absent | EntryClass::Other => {
            if let Some(removed) = node.subdirs.remove(next_seg) {
                collect_deleted_paths(&next_prefix, &removed, &mut report.deleted);
            }
            if node.files.remove(next_seg).is_some() {
                report.deleted.push(next_prefix.clone());
            }
            ctx.mark_resolved_non_dir(&next_prefix);
            node.recompute_merkle();
            Ok(())
        }
    }
}

/// Rescan ONLY the immediate entries of `abs_dir`, scanning newly appeared child directories
/// via [`scan_dir_full`] while never descending into already-tracked untouched child dirs.
fn rescan_single_dir_level(
    abs_dir: &Path,
    prefix: &str,
    node: &mut DirMerkleNode,
    ctx: &mut ScanCtx,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    let dir_meta = if prefix.is_empty() {
        match fs::metadata(abs_dir) {
            Ok(m) if m.is_dir() => m,
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            Ok(_) | Err(_) => {
                collect_deleted_paths(prefix, node, &mut report.deleted);
                node.files.clear();
                node.subdirs.clear();
                return Ok(());
            }
        }
    } else {
        match fs::symlink_metadata(abs_dir) {
            Ok(m) if m.file_type().is_dir() && !is_nested_git_repo(abs_dir) => m,
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            Ok(_) | Err(_) => {
                collect_deleted_paths(prefix, node, &mut report.deleted);
                node.files.clear();
                node.subdirs.clear();
                return Ok(());
            }
        }
    };

    report.dirs_inspected += 1;
    node.dir_mtime_ns = mtime_ns(&dir_meta);

    let mut seen_files: BTreeSet<String> = BTreeSet::new();
    let mut seen_dirs: BTreeSet<String> = BTreeSet::new();
    let entries = read_sorted_dir_entries(abs_dir)?;

    for entry in entries {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname == ".git" {
            continue;
        }
        let full = entry.path();
        let rel = join_rel(prefix, &fname);
        match classify_path(&full)? {
            EntryClass::RegularDir => match node.subdirs.entry(fname.clone()) {
                std::collections::btree_map::Entry::Occupied(_) => {
                    seen_dirs.insert(fname);
                }
                std::collections::btree_map::Entry::Vacant(vacant) => {
                    let mut child = DirMerkleNode::default();
                    scan_dir_full(&full, &rel, &mut child, ctx, report)?;
                    ctx.mark_full_scanned(&rel);
                    if !child.files.is_empty() || !child.subdirs.is_empty() {
                        seen_dirs.insert(fname);
                        vacant.insert(child);
                    }
                }
            },
            EntryClass::RegularFile(meta) => {
                seen_files.insert(fname.clone());
                update_regular_file_entry(&full, &rel, &fname, &meta, node, ctx, report)?;
                ctx.mark_resolved_non_dir(&rel);
            }
            EntryClass::Symlink(meta) => {
                seen_files.insert(fname.clone());
                update_symlink_entry(&full, &rel, &fname, &meta, node, ctx, report)?;
                ctx.mark_resolved_non_dir(&rel);
            }
            EntryClass::Gitlink(meta) => {
                seen_files.insert(fname.clone());
                update_gitlink_entry(&full, &rel, &fname, &meta, node, report)?;
                ctx.mark_resolved_non_dir(&rel);
            }
            EntryClass::Absent | EntryClass::Other => {}
        }
    }

    prune_missing_entries(prefix, node, &seen_files, &seen_dirs, Some(ctx), report);
    Ok(())
}

fn scan_dir_full(
    abs_dir: &Path,
    prefix: &str,
    node: &mut DirMerkleNode,
    ctx: &mut ScanCtx,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    report.dirs_inspected += 1;
    node.dir_mtime_ns = mtime_ns(&fs::metadata(abs_dir)?);

    let mut seen_files: BTreeSet<String> = BTreeSet::new();
    let mut seen_dirs: BTreeSet<String> = BTreeSet::new();
    let entries = read_sorted_dir_entries(abs_dir)?;

    for entry in entries {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname == ".git" {
            continue;
        }
        let full = entry.path();
        let rel = join_rel(prefix, &fname);
        match classify_path(&full)? {
            EntryClass::RegularDir => {
                let mut child = node.subdirs.remove(&fname).unwrap_or_default();
                scan_dir_full(&full, &rel, &mut child, ctx, report)?;
                if !child.files.is_empty() || !child.subdirs.is_empty() {
                    seen_dirs.insert(fname.clone());
                    node.subdirs.insert(fname, child);
                }
            }
            EntryClass::RegularFile(meta) => {
                seen_files.insert(fname.clone());
                update_regular_file_entry(&full, &rel, &fname, &meta, node, ctx, report)?;
            }
            EntryClass::Symlink(meta) => {
                seen_files.insert(fname.clone());
                update_symlink_entry(&full, &rel, &fname, &meta, node, ctx, report)?;
            }
            EntryClass::Gitlink(meta) => {
                seen_files.insert(fname.clone());
                update_gitlink_entry(&full, &rel, &fname, &meta, node, report)?;
            }
            EntryClass::Absent | EntryClass::Other => {}
        }
    }

    prune_missing_entries(prefix, node, &seen_files, &seen_dirs, None, report);
    node.recompute_merkle();
    Ok(())
}

fn read_sorted_dir_entries(abs_dir: &Path) -> Result<Vec<fs::DirEntry>, KineticError> {
    let mut entries = Vec::new();
    for item in fs::read_dir(abs_dir)? {
        match item {
            Ok(e) => entries.push(e),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        }
    }
    entries.sort_by_key(|e| e.file_name());
    Ok(entries)
}

fn prune_missing_entries(
    prefix: &str,
    node: &mut DirMerkleNode,
    seen_files: &BTreeSet<String>,
    seen_dirs: &BTreeSet<String>,
    mut ctx: Option<&mut ScanCtx>,
    report: &mut DirstateScanReport,
) {
    let removed_files: Vec<String> = node
        .files
        .keys()
        .filter(|k| !seen_files.contains(*k))
        .cloned()
        .collect();
    for rf in removed_files {
        node.files.remove(&rf);
        report.deleted.push(join_rel(prefix, &rf));
    }

    let removed_dirs: Vec<String> = node
        .subdirs
        .keys()
        .filter(|k| !seen_dirs.contains(*k))
        .cloned()
        .collect();
    for rd in removed_dirs {
        if let Some(sub) = node.subdirs.remove(&rd) {
            let sub_prefix = join_rel(prefix, &rd);
            collect_deleted_paths(&sub_prefix, &sub, &mut report.deleted);
            if let Some(c) = ctx.as_deref_mut() {
                c.mark_resolved_non_dir(&sub_prefix);
            }
        }
    }
}

fn update_regular_file_entry(
    full: &Path,
    rel_file: &str,
    fname: &str,
    meta: &fs::Metadata,
    node: &mut DirMerkleNode,
    ctx: &ScanCtx,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    let stat_size = meta.len();
    let mt = mtime_ns(meta);
    let ct = ctime_ns(meta);
    let (ino, dev) = stat_ino_dev(meta);
    let exec = is_executable(meta);

    if let Some(existing) = node.files.get(fname) {
        let stat_matches = existing.kind == DirstateEntryKind::Regular
            && existing.size == stat_size
            && existing.mtime_ns == mt
            && existing.ctime_ns == ct
            && existing.ino == ino
            && existing.dev == dev
            && existing.executable == exec;
        if stat_matches && !ctx.is_stat_racy(mt, ct) {
            return Ok(());
        }
        let bytes = fs::read(full)?;
        report.files_hashed += 1;
        let digest = sha256_hex(&bytes);
        let changed = existing.kind != DirstateEntryKind::Regular
            || digest != existing.sha256
            || exec != existing.executable;
        node.files.insert(
            fname.to_string(),
            FileStatRecord {
                size: bytes.len() as u64,
                mtime_ns: mt,
                ctime_ns: ct,
                ino,
                dev,
                kind: DirstateEntryKind::Regular,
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
                size: bytes.len() as u64,
                mtime_ns: mt,
                ctime_ns: ct,
                ino,
                dev,
                kind: DirstateEntryKind::Regular,
                sha256: digest,
                executable: exec,
            },
        );
        report.added.push(rel_file.to_string());
    }
    Ok(())
}

fn update_symlink_entry(
    full: &Path,
    rel_file: &str,
    fname: &str,
    meta: &fs::Metadata,
    node: &mut DirMerkleNode,
    ctx: &ScanCtx,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    let stat_size = meta.len();
    let mt = mtime_ns(meta);
    let ct = ctime_ns(meta);
    let (ino, dev) = stat_ino_dev(meta);

    if let Some(existing) = node.files.get(fname) {
        let stat_matches = existing.kind == DirstateEntryKind::Symlink
            && existing.size == stat_size
            && existing.mtime_ns == mt
            && existing.ctime_ns == ct
            && existing.ino == ino
            && existing.dev == dev
            && !existing.executable;
        if stat_matches && !ctx.is_stat_racy(mt, ct) {
            return Ok(());
        }
        let target = fs::read_link(full)?;
        let target_bytes = symlink_target_bytes(&target);
        report.files_hashed += 1;
        let digest = hash_symlink_target(&target_bytes);
        let size = target_bytes.len() as u64;
        let changed = existing.kind != DirstateEntryKind::Symlink
            || digest != existing.sha256
            || existing.executable;
        node.files.insert(
            fname.to_string(),
            FileStatRecord {
                size,
                mtime_ns: mt,
                ctime_ns: ct,
                ino,
                dev,
                kind: DirstateEntryKind::Symlink,
                sha256: digest,
                executable: false,
            },
        );
        if changed {
            report.modified.push(rel_file.to_string());
        }
    } else {
        let target = fs::read_link(full)?;
        let target_bytes = symlink_target_bytes(&target);
        report.files_hashed += 1;
        let digest = hash_symlink_target(&target_bytes);
        let size = target_bytes.len() as u64;
        node.files.insert(
            fname.to_string(),
            FileStatRecord {
                size,
                mtime_ns: mt,
                ctime_ns: ct,
                ino,
                dev,
                kind: DirstateEntryKind::Symlink,
                sha256: digest,
                executable: false,
            },
        );
        report.added.push(rel_file.to_string());
    }
    Ok(())
}

fn update_gitlink_entry(
    full: &Path,
    rel_file: &str,
    fname: &str,
    meta: &fs::Metadata,
    node: &mut DirMerkleNode,
    report: &mut DirstateScanReport,
) -> Result<(), KineticError> {
    let mt = mtime_ns(meta);
    let ct = ctime_ns(meta);
    let (ino, dev) = stat_ino_dev(meta);

    // Submodule HEAD moves mutate files inside `.git/` (or an external `.git/modules/<name>`
    // gitdir) without necessarily updating the submodule directory's own mtime/ctime/ino.
    // Always re-resolve the submodule HEAD marker so commit advances are never missed.
    let marker = resolve_submodule_head_marker(full);
    report.files_hashed += 1;
    let digest = hash_gitlink_marker(&marker);

    if let Some(existing) = node.files.get(fname) {
        let changed = existing.kind != DirstateEntryKind::Gitlink
            || digest != existing.sha256
            || existing.executable;
        node.files.insert(
            fname.to_string(),
            FileStatRecord {
                size: 0,
                mtime_ns: mt,
                ctime_ns: ct,
                ino,
                dev,
                kind: DirstateEntryKind::Gitlink,
                sha256: digest,
                executable: false,
            },
        );
        if changed {
            report.modified.push(rel_file.to_string());
        }
    } else {
        node.files.insert(
            fname.to_string(),
            FileStatRecord {
                size: 0,
                mtime_ns: mt,
                ctime_ns: ct,
                ino,
                dev,
                kind: DirstateEntryKind::Gitlink,
                sha256: digest,
                executable: false,
            },
        );
        report.added.push(rel_file.to_string());
    }
    Ok(())
}

fn hash_symlink_target(target_bytes: &[u8]) -> String {
    let mut buf = Vec::with_capacity(8 + target_bytes.len());
    buf.extend_from_slice(b"symlink:");
    buf.extend_from_slice(target_bytes);
    sha256_hex(&buf)
}

fn hash_gitlink_marker(marker: &str) -> String {
    let mut buf = Vec::with_capacity(8 + marker.len());
    buf.extend_from_slice(b"gitlink:");
    buf.extend_from_slice(marker.as_bytes());
    sha256_hex(&buf)
}

fn is_nested_git_repo(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(".git")).is_ok()
}

fn resolve_submodule_head_marker(sub_dir: &Path) -> String {
    let dot_git = sub_dir.join(".git");
    let git_dir = match fs::symlink_metadata(&dot_git) {
        Ok(meta) if meta.file_type().is_dir() => dot_git,
        Ok(meta) if meta.file_type().is_file() => match fs::read_to_string(&dot_git) {
            Ok(content) => match arks_repo::parse_gitdir_file(&content, sub_dir) {
                Ok(resolved) => resolved,
                Err(_) => return format!("invalid-gitfile:{}", content.trim()),
            },
            Err(_) => return "unreadable-gitfile".to_string(),
        },
        Ok(meta) if meta.file_type().is_symlink() => {
            if dot_git.is_dir() {
                dot_git
            } else if dot_git.is_file() {
                match fs::read_to_string(&dot_git) {
                    Ok(content) => match arks_repo::parse_gitdir_file(&content, sub_dir) {
                        Ok(resolved) => resolved,
                        Err(_) => return format!("invalid-gitfile:{}", content.trim()),
                    },
                    Err(_) => return "unreadable-gitfile".to_string(),
                }
            } else {
                return "dangling-git-symlink".to_string();
            }
        }
        _ => return "missing-gitdir".to_string(),
    };

    if let Ok(repo) = arks_repo::Repository::open(&git_dir)
        && let Ok(oid) = repo.head_oid()
    {
        return oid.to_hex();
    }

    resolve_head_lightweight(&git_dir).unwrap_or_else(|| "unborn".to_string())
}

fn resolve_head_lightweight(git_dir: &Path) -> Option<String> {
    let common_dir = resolve_common_dir(git_dir);
    let head_raw = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let mut current = head_raw.trim().to_string();
    if current.is_empty() {
        return None;
    }

    for _ in 0..8 {
        let Some(rest) = current.strip_prefix("ref:") else {
            return Some(current.to_ascii_lowercase());
        };
        let ref_name = rest.trim();
        if ref_name.is_empty()
            || ref_name.contains("..")
            || ref_name.starts_with('/')
            || ref_name.contains('\\')
        {
            return Some(format!("invalid-ref:{ref_name}"));
        }
        if let Some(val) = read_trimmed_ref_file(&join_rel_normalized(git_dir, ref_name))
            .or_else(|| read_trimmed_ref_file(&join_rel_normalized(&common_dir, ref_name)))
        {
            current = val;
            continue;
        }
        if let Some(oid) = lookup_packed_ref(&git_dir.join("packed-refs"), ref_name)
            .or_else(|| lookup_packed_ref(&common_dir.join("packed-refs"), ref_name))
        {
            return Some(oid);
        }
        return Some(format!("unborn:{ref_name}"));
    }

    Some("symref-loop".to_string())
}

fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    let commondir_file = git_dir.join("commondir");
    let Ok(raw) = fs::read_to_string(&commondir_file) else {
        return git_dir.to_path_buf();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return git_dir.to_path_buf();
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        join_rel_normalized(git_dir, trimmed)
    }
}

fn read_trimmed_ref_file(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn lookup_packed_ref(packed_refs: &Path, ref_name: &str) -> Option<String> {
    let content = fs::read_to_string(packed_refs).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        if let Some((oid, name)) = trimmed.split_once(' ')
            && name.trim() == ref_name
            && !oid.is_empty()
        {
            return Some(oid.to_ascii_lowercase());
        }
    }
    None
}

fn collect_deleted_paths(prefix: &str, node: &DirMerkleNode, out: &mut Vec<String>) {
    for fname in node.files.keys() {
        out.push(join_rel(prefix, fname));
    }
    for (dname, sub) in &node.subdirs {
        let sub_prefix = join_rel(prefix, dname);
        collect_deleted_paths(&sub_prefix, sub, out);
    }
}

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn mtime_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[cfg(unix)]
fn ctime_ns(meta: &fs::Metadata) -> u128 {
    use std::os::unix::fs::MetadataExt;
    let secs = meta.ctime();
    if secs < 0 {
        return 0;
    }
    let nsec = meta.ctime_nsec().max(0);
    (secs as u128)
        .saturating_mul(1_000_000_000)
        .saturating_add(nsec as u128)
}

#[cfg(not(unix))]
fn ctime_ns(_meta: &fs::Metadata) -> u128 {
    0
}

#[cfg(unix)]
fn stat_ino_dev(meta: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.ino(), meta.dev())
}

#[cfg(not(unix))]
fn stat_ino_dev(_meta: &fs::Metadata) -> (u64, u64) {
    (0, 0)
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn symlink_target_bytes(target: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    target.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn symlink_target_bytes(target: &Path) -> Vec<u8> {
    target.to_string_lossy().as_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::time::Duration;
    use tempfile::TempDir;

    fn set_file_mtime(path: &Path, time: SystemTime) {
        let f = OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(time).unwrap();
    }

    fn rewrite_same_mtime(path: &Path, content: &[u8], mtime: SystemTime) {
        let mut f = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)
            .unwrap();
        f.write_all(content).unwrap();
        f.flush().unwrap();
        f.set_modified(mtime).unwrap();
    }

    fn assert_matches_full_build(root: &Path, ds: &DirstateV2) {
        let (fresh, _) = DirstateV2::build_full(root).unwrap();
        assert_eq!(
            ds.root.merkle_hash, fresh.root.merkle_hash,
            "incremental root merkle hash diverged from build_full"
        );
        assert_eq!(
            ds.flattened_entries(),
            fresh.flattened_entries(),
            "incremental flattened entries diverged from build_full"
        );
    }

    #[test]
    fn racy_git_same_tick_same_length_rewrite_always_detected() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("racy.txt");
        fs::write(&file, b"aaaa").unwrap();
        let orig_mtime = fs::metadata(&file).unwrap().modified().unwrap();

        let (mut ds, full_rep) = DirstateV2::build_full(dir.path()).unwrap();
        assert_eq!(ds.version, DirstateV2::FORMAT_VERSION);
        assert!(ds.scan_ts_ns > 0);
        assert_eq!(full_rep.files_hashed, 1);

        // Rewrite exact same byte length and explicitly restore the original mtime.
        rewrite_same_mtime(&file, b"bbbb", orig_mtime);

        // Also match cached ctime_ns to simulate same-tick coarse ctime or non-Unix platforms
        // where ctime_ns is 0, proving the racy-git smudge window alone catches the edit.
        let disk_ct = ctime_ns(&fs::symlink_metadata(&file).unwrap());
        if let Some(rec) = ds.root.files.get_mut("racy.txt") {
            rec.ctime_ns = disk_ct;
        }

        let inc = ds
            .scan_incremental(dir.path(), Some(&[String::new()]))
            .unwrap();
        assert_eq!(inc.modified, vec!["racy.txt"]);
        assert_eq!(inc.files_hashed, 1);
        assert_eq!(
            ds.root.files.get("racy.txt").unwrap().sha256,
            sha256_hex(b"bbbb")
        );
        assert_matches_full_build(dir.path(), &ds);
    }

    #[test]
    fn racy_git_future_mtime_and_backward_clock_always_rehash() {
        let dir = TempDir::new().unwrap();
        let settled = dir.path().join("settled.txt");
        let future = dir.path().join("future.txt");
        fs::write(&settled, b"old-content").unwrap();
        fs::write(&future, b"future-content").unwrap();

        let past = SystemTime::now()
            .checked_sub(Duration::from_secs(10))
            .unwrap();
        let ahead = SystemTime::now() + Duration::from_secs(60);
        set_file_mtime(&settled, past);
        set_file_mtime(&future, ahead);

        // Allow `settled.txt`'s Unix ctime (updated by `set_modified`) to age strictly past
        // the 10 ms test racy window before taking the baseline scan.
        std::thread::sleep(Duration::from_millis(25));

        let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
        ds = ds.with_racy_window_ns(10_000_000);

        // `settled.txt` hits the stat cache (0 hashes), while `future.txt` MUST re-hash.
        let rep = ds.scan_incremental(dir.path(), None).unwrap();
        assert_eq!(
            rep.files_hashed, 1,
            "only the future-mtime file must be re-hashed"
        );
        assert!(rep.modified.is_empty());

        // Same-length rewrite keeping the exact future mtime MUST be detected.
        let future_mtime = fs::metadata(&future).unwrap().modified().unwrap();
        rewrite_same_mtime(&future, b"FUTURE-CONTENT", future_mtime);
        let future_ct = ctime_ns(&fs::symlink_metadata(&future).unwrap());
        if let Some(rec) = ds.root.files.get_mut("future.txt") {
            rec.ctime_ns = future_ct;
        }
        let mod_rep = ds.scan_incremental(dir.path(), None).unwrap();
        assert_eq!(mod_rep.modified, vec!["future.txt"]);

        // Simulate a backward system-clock jump: every visited entry must be re-hashed.
        ds.scan_ts_ns = now_ns().saturating_add(60_000_000_000);
        let back_rep = ds.scan_incremental(dir.path(), None).unwrap();
        assert_eq!(
            back_rep.files_hashed, 2,
            "backward clock jump must re-hash all visited files"
        );
    }

    #[test]
    fn racy_git_survives_unrelated_targeted_scan() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("dir_a")).unwrap();
        fs::create_dir_all(dir.path().join("dir_b")).unwrap();
        let file_a = dir.path().join("dir_a/a.txt");
        let file_b = dir.path().join("dir_b/b.txt");
        fs::write(&file_a, b"aaaa").unwrap();
        fs::write(&file_b, b"bbbb").unwrap();
        let orig_mtime_a = fs::metadata(&file_a).unwrap().modified().unwrap();

        let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();

        // Racily rewrite dir_a/a.txt with identical length & original mtime right after build_full.
        rewrite_same_mtime(&file_a, b"xxxx", orig_mtime_a);
        let ct_a = ctime_ns(&fs::symlink_metadata(&file_a).unwrap());
        if let Some(rec) = ds
            .root
            .subdirs
            .get_mut("dir_a")
            .and_then(|d| d.files.get_mut("a.txt"))
        {
            rec.ctime_ns = ct_a;
        }

        // Wait longer than the racy window and run a targeted scan on unrelated `dir_b`.
        std::thread::sleep(Duration::from_millis(35));
        let b_rep = ds
            .scan_incremental(dir.path(), Some(&["dir_b".to_string()]))
            .unwrap();
        assert_eq!(b_rep.dirs_inspected, 1);

        // Subsequent full scan MUST still detect the racy edit in `dir_a/a.txt`!
        let full_rep = ds.scan_incremental(dir.path(), None).unwrap();
        assert_eq!(full_rep.modified, vec!["dir_a/a.txt"]);
        assert_matches_full_build(dir.path(), &ds);
    }

    #[test]
    fn settled_files_hit_stat_cache_with_zero_rehash() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("stable.txt");
        fs::write(&file, b"stable payload\n").unwrap();
        // Explicitly set mtime to wall-clock `now()` immediately before `build_full` so coarse
        // Windows NTFS write ticks (15.625 ms) never backdate the entry out of the racy window.
        set_file_mtime(&file, SystemTime::now());

        let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
        ds = ds.with_racy_window_ns(40_000_000); // 40 ms (> NTFS 15.625 ms tick)

        // Immediately inside the racy window, the entry must be re-hashed.
        let rep1 = ds.scan_incremental(dir.path(), None).unwrap();
        assert_eq!(rep1.files_hashed, 1);
        assert!(rep1.modified.is_empty());

        // Sleep past the 40 ms racy window, clear the prior in-window smudge on the first
        // post-settlement scan, and verify the settled scan hits the stat cache with zero hashes.
        std::thread::sleep(Duration::from_millis(65));
        let rep_clear = ds.scan_incremental(dir.path(), None).unwrap();
        assert_eq!(rep_clear.files_hashed, 1);
        assert!(rep_clear.modified.is_empty());

        let rep2 = ds.scan_incremental(dir.path(), None).unwrap();
        assert_eq!(rep2.files_hashed, 0);
        assert!(rep2.modified.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn unix_full_stat_identity_exec_bit_and_inode_replacement() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let script = dir.path().join("run.sh");
        fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();

        let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
        let rec = ds.root.files.get("run.sh").unwrap();
        assert_eq!(rec.kind, DirstateEntryKind::Regular);
        assert!(!rec.executable);
        assert_ne!(rec.ino, 0);
        assert_ne!(rec.ctime_ns, 0);
        let merkle_before = ds.root.merkle_hash.clone();

        // Flip executable bit without changing file contents.
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let exec_rep = ds
            .scan_incremental(dir.path(), Some(&[String::new()]))
            .unwrap();
        assert_eq!(exec_rep.modified, vec!["run.sh"]);
        assert!(ds.root.files.get("run.sh").unwrap().executable);
        assert_ne!(exec_rep.root_merkle_hash, merkle_before);

        // Replace via rename with a fresh inode having the exact same size and backdated mtime.
        let orig_mtime = fs::metadata(&script).unwrap().modified().unwrap();
        let tmp = dir.path().join("run.sh.replacement");
        fs::write(&tmp, b"#!/bin/sh\necho NO\n").unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
        set_file_mtime(&tmp, orig_mtime);
        fs::rename(&tmp, &script).unwrap();

        // Even with racy_window_ns == 0 and old scan_ts_ns, inode/ctime change catches the swap.
        ds = ds.with_racy_window_ns(0);
        let swap_rep = ds
            .scan_incremental(dir.path(), Some(&[String::new()]))
            .unwrap();
        assert_eq!(swap_rep.modified, vec!["run.sh"]);
        assert_matches_full_build(dir.path(), &ds);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_regular_dangling_and_dir_loop_never_dereferenced() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let target = dir.path().join("real.txt");
        fs::write(&target, b"target v1").unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/inside.txt"), b"inside").unwrap();

        let link_file = dir.path().join("link_file");
        let link_dangling = dir.path().join("link_dangling");
        let link_dir = dir.path().join("link_dir");
        let link_self = dir.path().join("link_self");
        symlink("real.txt", &link_file).unwrap();
        symlink("does/not/exist", &link_dangling).unwrap();
        symlink("sub", &link_dir).unwrap();
        symlink(".", &link_self).unwrap();

        let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
        let flat = ds.flattened_entries();
        assert_eq!(flat.len(), 6);
        assert_eq!(flat["real.txt"].kind, DirstateEntryKind::Regular);
        assert_eq!(flat["sub/inside.txt"].kind, DirstateEntryKind::Regular);
        for (name, expected_target) in [
            ("link_file", "real.txt"),
            ("link_dangling", "does/not/exist"),
            ("link_dir", "sub"),
            ("link_self", "."),
        ] {
            let rec = &flat[name];
            assert_eq!(rec.kind, DirstateEntryKind::Symlink);
            assert!(!rec.executable);
            assert_eq!(rec.size, expected_target.len() as u64);
            assert_eq!(rec.sha256, hash_symlink_target(expected_target.as_bytes()));
        }
        assert!(
            !flat.contains_key("link_dir/inside.txt"),
            "must never recurse through directory symlink"
        );
        assert!(
            !flat.contains_key("link_self/real.txt"),
            "must never recurse through cyclic self symlink"
        );

        // Editing target file must NOT mark `link_file` modified.
        fs::write(&target, b"target v2").unwrap();
        let rep1 = ds
            .scan_incremental(dir.path(), Some(&[String::new()]))
            .unwrap();
        assert_eq!(rep1.modified, vec!["real.txt"]);

        // Retargeting `link_dangling` to a same-length target MUST be detected.
        fs::remove_file(&link_dangling).unwrap();
        symlink("does/not/match", &link_dangling).unwrap();
        let rep2 = ds
            .scan_incremental(dir.path(), Some(&[String::new()]))
            .unwrap();
        assert_eq!(rep2.modified, vec!["link_dangling"]);
        assert_matches_full_build(dir.path(), &ds);
    }

    #[test]
    fn submodule_gitlink_tracks_head_without_recursing_dir_and_gitfile() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        // Submodule 1: embedded `.git/` directory.
        let sub1 = root.join("deps/sub_dir");
        fs::create_dir_all(sub1.join(".git/refs/heads")).unwrap();
        fs::write(sub1.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
        let oid_a = "1111111111111111111111111111111111111111";
        let oid_b = "2222222222222222222222222222222222222222";
        fs::write(sub1.join(".git/refs/heads/main"), format!("{oid_a}\n")).unwrap();
        fs::write(sub1.join("inner.rs"), b"fn inner() {}\n").unwrap();

        // Submodule 2: `.git` gitfile pointing to `../../.git/modules/sub_file`.
        let modules_dir = root.join(".git/modules/sub_file");
        fs::create_dir_all(&modules_dir).unwrap();
        let oid_c = "3333333333333333333333333333333333333333";
        let oid_d = "4444444444444444444444444444444444444444";
        fs::write(modules_dir.join("HEAD"), format!("{oid_c}\n")).unwrap();
        let sub2 = root.join("deps/sub_file");
        fs::create_dir_all(&sub2).unwrap();
        fs::write(sub2.join(".git"), b"gitdir: ../../.git/modules/sub_file\n").unwrap();
        fs::write(sub2.join("nested.rs"), b"fn nested() {}\n").unwrap();

        let (mut ds, _) = DirstateV2::build_full(root).unwrap();
        let flat = ds.flattened_entries();
        assert_eq!(flat.len(), 2);
        assert_eq!(flat["deps/sub_dir"].kind, DirstateEntryKind::Gitlink);
        assert_eq!(flat["deps/sub_dir"].sha256, hash_gitlink_marker(oid_a));
        assert_eq!(flat["deps/sub_file"].kind, DirstateEntryKind::Gitlink);
        assert_eq!(flat["deps/sub_file"].sha256, hash_gitlink_marker(oid_c));
        assert!(!flat.contains_key("deps/sub_dir/inner.rs"));
        assert!(!flat.contains_key("deps/sub_file/nested.rs"));

        // Editing working files inside submodules does not alter gitlink digest.
        fs::write(sub1.join("inner.rs"), b"fn changed_inner() {}\n").unwrap();
        let untouched_rep = ds
            .scan_incremental(root, Some(&["deps".to_string()]))
            .unwrap();
        assert!(untouched_rep.modified.is_empty());

        // Advance both submodule HEAD commits and scan via parent dir hint & direct submodule hint.
        fs::write(sub1.join(".git/refs/heads/main"), format!("{oid_b}\n")).unwrap();
        let move1 = ds
            .scan_incremental(root, Some(&["deps".to_string()]))
            .unwrap();
        assert_eq!(move1.modified, vec!["deps/sub_dir"]);
        assert_eq!(
            ds.flattened_entries()["deps/sub_dir"].sha256,
            hash_gitlink_marker(oid_b)
        );

        fs::write(modules_dir.join("HEAD"), format!("{oid_d}\n")).unwrap();
        let move2 = ds
            .scan_incremental(root, Some(&["deps/sub_file".to_string()]))
            .unwrap();
        assert_eq!(move2.modified, vec!["deps/sub_file"]);
        assert_eq!(
            ds.flattened_entries()["deps/sub_file"].sha256,
            hash_gitlink_marker(oid_d)
        );
        assert_matches_full_build(root, &ds);
    }

    #[test]
    fn type_transitions_and_new_nested_subdirs_match_build_full() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        fs::write(root.join("alpha"), b"file alpha").unwrap();
        fs::create_dir_all(root.join("beta/sub")).unwrap();
        fs::write(root.join("beta/sub/deep.txt"), b"deep").unwrap();
        fs::create_dir_all(root.join("gamma")).unwrap();
        fs::write(root.join("gamma/g.txt"), b"g").unwrap();

        let (mut ds, _) = DirstateV2::build_full(root).unwrap();

        // 1. File `alpha` -> RegularDir `alpha/nested/leaf.txt` (hinted via parent `""` and `"alpha"`).
        fs::remove_file(root.join("alpha")).unwrap();
        fs::create_dir_all(root.join("alpha/nested")).unwrap();
        fs::write(root.join("alpha/nested/leaf.txt"), b"leaf").unwrap();

        // 2. RegularDir `beta` -> RegularFile `beta` (hinted via nested child `"beta/sub"`!).
        fs::remove_dir_all(root.join("beta")).unwrap();
        fs::write(root.join("beta"), b"now a file").unwrap();

        // 3. RegularDir `gamma` -> Gitlink `gamma` (hinted via `"gamma"`).
        fs::create_dir_all(root.join("gamma/.git")).unwrap();
        fs::write(
            root.join("gamma/.git/HEAD"),
            b"5555555555555555555555555555555555555555\n",
        )
        .unwrap();

        // 4. Brand-new nested subdir `delta/x/y/z.txt` under root + overlapping/Windows hints + `.git`.
        fs::create_dir_all(root.join("delta/x/y")).unwrap();
        fs::write(root.join("delta/x/y/z.txt"), b"z").unwrap();

        let hints = vec![
            ".git".to_string(),
            ".\\".to_string(),
            "alpha".to_string(),
            "alpha\\nested\\".to_string(),
            "beta/sub".to_string(),
            "gamma".to_string(),
            "delta".to_string(),
            "delta//x/y".to_string(),
        ];
        let rep = ds.scan_incremental(root, Some(&hints)).unwrap();
        assert_eq!(
            rep.added,
            vec!["alpha/nested/leaf.txt", "beta", "delta/x/y/z.txt", "gamma"]
        );
        assert_eq!(
            rep.deleted,
            vec!["alpha", "beta/sub/deep.txt", "gamma/g.txt"]
        );
        assert_matches_full_build(root, &ds);

        // 5. Gitlink `gamma` -> RegularDir `gamma/g.txt` (remove `.git` inside `gamma`).
        fs::remove_dir_all(root.join("gamma/.git")).unwrap();
        let rep2 = ds
            .scan_incremental(root, Some(&["gamma".to_string()]))
            .unwrap();
        assert_eq!(rep2.deleted, vec!["gamma"]);
        assert_eq!(rep2.added, vec!["gamma/g.txt"]);
        assert_matches_full_build(root, &ds);

        // 6. Delete `alpha/nested/leaf.txt` leaving empty `alpha/nested/` -> pruned identically.
        fs::remove_file(root.join("alpha/nested/leaf.txt")).unwrap();
        let rep3 = ds
            .scan_incremental(root, Some(&["alpha/nested".to_string()]))
            .unwrap();
        assert_eq!(rep3.deleted, vec!["alpha/nested/leaf.txt"]);
        assert_matches_full_build(root, &ds);

        // 7. File `beta` -> RegularDir `beta/child.txt` via direct hint `"beta"` (without hinting `""`).
        fs::remove_file(root.join("beta")).unwrap();
        fs::create_dir_all(root.join("beta")).unwrap();
        fs::write(root.join("beta/child.txt"), b"child").unwrap();
        let rep4 = ds
            .scan_incremental(root, Some(&["beta".to_string()]))
            .unwrap();
        assert_eq!(rep4.deleted, vec!["beta"]);
        assert_eq!(rep4.added, vec!["beta/child.txt"]);
        assert_matches_full_build(root, &ds);
    }

    #[cfg(unix)]
    #[test]
    fn dir_replaced_by_symlink_to_dir_transitions_cleanly() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("real_dir")).unwrap();
        fs::write(root.join("real_dir/r.txt"), b"r").unwrap();
        fs::create_dir_all(root.join("swap_me/inner")).unwrap();
        fs::write(root.join("swap_me/inner/old.txt"), b"old").unwrap();

        let (mut ds, _) = DirstateV2::build_full(root).unwrap();

        // Replace `swap_me/` directory with a symlink pointing to `real_dir`!
        fs::remove_dir_all(root.join("swap_me")).unwrap();
        symlink("real_dir", root.join("swap_me")).unwrap();

        // Hint passes through old nested path `swap_me/inner` — must NOT follow the symlink!
        let rep = ds
            .scan_incremental(root, Some(&["swap_me/inner".to_string()]))
            .unwrap();
        assert_eq!(rep.deleted, vec!["swap_me/inner/old.txt"]);
        assert_eq!(rep.added, vec!["swap_me"]);
        assert_eq!(
            ds.flattened_entries()["swap_me"].kind,
            DirstateEntryKind::Symlink
        );
        assert_matches_full_build(root, &ds);

        // Transition symlink `swap_me` -> regular file `swap_me`.
        fs::remove_file(root.join("swap_me")).unwrap();
        fs::write(root.join("swap_me"), b"plain").unwrap();
        let rep2 = ds
            .scan_incremental(root, Some(&["swap_me".to_string()]))
            .unwrap();
        assert_eq!(rep2.modified, vec!["swap_me"]);
        assert_eq!(
            ds.flattened_entries()["swap_me"].kind,
            DirstateEntryKind::Regular
        );
        assert_matches_full_build(root, &ds);
    }

    #[test]
    fn legacy_v2_json_upgrades_and_future_version_rejected_fail_closed() {
        let dir = TempDir::new().unwrap();
        let wt = dir.path().join("wt");
        let git_dir = dir.path().join("git");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join("hello.txt"), b"hello").unwrap();

        // Write a legacy v2 JSON missing `scan_ts_ns`, `racy_window_ns`, `ctime_ns`, `ino`, `dev`, `kind`.
        ensure_kinetic_layout(&git_dir).unwrap();
        let legacy_json = serde_json::json!({
            "version": 2,
            "root": {
                "dir_mtime_ns": 1,
                "merkle_hash": "0".repeat(64),
                "files": {
                    "hello.txt": {
                        "size": 5,
                        "mtime_ns": 1,
                        "sha256": sha256_hex(b"hello"),
                        "executable": false
                    }
                },
                "subdirs": {}
            }
        });
        fs::write(
            workspaces_dir(&git_dir).join("default.dirstate.json"),
            serde_json::to_vec(&legacy_json).unwrap(),
        )
        .unwrap();

        let mut loaded = DirstateV2::load(&git_dir, "default").unwrap().unwrap();
        assert_eq!(loaded.version, 2);
        assert_eq!(loaded.racy_window_ns, DirstateV2::DEFAULT_RACY_WINDOW_NS);
        assert_eq!(
            loaded.root.files["hello.txt"].kind,
            DirstateEntryKind::Regular
        );

        let rep = loaded.scan_incremental(&wt, None).unwrap();
        assert_eq!(loaded.version, DirstateV2::FORMAT_VERSION);
        assert!(loaded.scan_ts_ns > 0);
        assert_eq!(rep.files_hashed, 1);
        assert!(rep.modified.is_empty());
        assert_matches_full_build(&wt, &loaded);

        // Reject unsupported future schema version fail-closed.
        let future_json = serde_json::json!({
            "version": 99,
            "root": {
                "dir_mtime_ns": 0,
                "merkle_hash": "",
                "files": {},
                "subdirs": {}
            }
        });
        fs::write(
            workspaces_dir(&git_dir).join("future.dirstate.json"),
            serde_json::to_vec(&future_json).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            DirstateV2::load(&git_dir, "future"),
            Err(KineticError::InvalidFormat(_))
        ));
    }

    #[test]
    fn targeted_scan_after_backward_clock_or_legacy_v2_preserves_rehash_for_unvisited_dirs() {
        // Part 1: Backward clock jump before an unrelated targeted scan on `dir_b`.
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("dir_a")).unwrap();
        fs::create_dir_all(dir.path().join("dir_b")).unwrap();
        let file_a = dir.path().join("dir_a/a.txt");
        let file_b = dir.path().join("dir_b/b.txt");
        fs::write(&file_a, b"aaaa").unwrap();
        fs::write(&file_b, b"bbbb").unwrap();

        let past = SystemTime::now()
            .checked_sub(Duration::from_secs(60))
            .unwrap();
        set_file_mtime(&file_a, past);
        set_file_mtime(&file_b, past);
        let orig_mtime_a = fs::metadata(&file_a).unwrap().modified().unwrap();

        let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
        ds = ds.with_racy_window_ns(10_000_000); // 10 ms

        // Rewrite `dir_a/a.txt` with identical length and mtime, syncing cached ctime so only
        // global watermark invalidation (`scan_ts_ns == 0`) forces re-hashing once settled.
        rewrite_same_mtime(&file_a, b"xxxx", orig_mtime_a);
        let ct_a = ctime_ns(&fs::symlink_metadata(&file_a).unwrap());
        if let Some(rec) = ds
            .root
            .subdirs
            .get_mut("dir_a")
            .and_then(|d| d.files.get_mut("a.txt"))
        {
            rec.ctime_ns = ct_a;
        }
        std::thread::sleep(Duration::from_millis(25));

        // Simulate a backward system-clock jump followed by an unrelated targeted scan on `dir_b`.
        ds.scan_ts_ns = now_ns().saturating_add(60_000_000_000);
        let b_rep = ds
            .scan_incremental(dir.path(), Some(&["dir_b".to_string()]))
            .unwrap();
        assert_eq!(b_rep.dirs_inspected, 1);
        assert_eq!(
            ds.scan_ts_ns, 0,
            "backward clock jump during targeted scan must invalidate global watermark to 0"
        );

        // Another targeted scan while `scan_ts_ns == 0` must leave `scan_ts_ns == 0`.
        let _ = ds
            .scan_incremental(dir.path(), Some(&["dir_b".to_string()]))
            .unwrap();
        assert_eq!(
            ds.scan_ts_ns, 0,
            "targeted scan must keep scan_ts_ns == 0 until a full scan completes"
        );

        // Subsequent full scan MUST still catch the same-length, same-mtime edit in `dir_a/a.txt`.
        let full_rep = ds.scan_incremental(dir.path(), None).unwrap();
        assert_eq!(full_rep.modified, vec!["dir_a/a.txt"]);
        assert!(ds.scan_ts_ns > 0);
        assert_matches_full_build(dir.path(), &ds);

        // Part 2: Legacy v2 load followed by an unrelated targeted scan on `dir_b`.
        let legacy_dir = TempDir::new().unwrap();
        let wt = legacy_dir.path().join("wt");
        let git_dir = legacy_dir.path().join("git");
        fs::create_dir_all(wt.join("dir_a")).unwrap();
        fs::create_dir_all(wt.join("dir_b")).unwrap();
        let leg_a = wt.join("dir_a/a.txt");
        let leg_b = wt.join("dir_b/b.txt");
        fs::write(&leg_a, b"aaaa").unwrap();
        fs::write(&leg_b, b"bbbb").unwrap();
        set_file_mtime(&leg_a, past);
        set_file_mtime(&leg_b, past);
        let leg_meta_a = fs::metadata(&leg_a).unwrap();
        let leg_mtime_a = leg_meta_a.modified().unwrap();
        let leg_mt_ns_a = u64::try_from(mtime_ns(&leg_meta_a)).unwrap();
        let leg_mt_ns_b = u64::try_from(mtime_ns(&fs::metadata(&leg_b).unwrap())).unwrap();

        ensure_kinetic_layout(&git_dir).unwrap();
        let legacy_json = serde_json::json!({
            "version": 2,
            "root": {
                "dir_mtime_ns": 1,
                "merkle_hash": "0".repeat(64),
                "files": {},
                "subdirs": {
                    "dir_a": {
                        "dir_mtime_ns": 1,
                        "merkle_hash": "0".repeat(64),
                        "files": {
                            "a.txt": {
                                "size": 4,
                                "mtime_ns": leg_mt_ns_a,
                                "sha256": sha256_hex(b"aaaa"),
                                "executable": false
                            }
                        },
                        "subdirs": {}
                    },
                    "dir_b": {
                        "dir_mtime_ns": 1,
                        "merkle_hash": "0".repeat(64),
                        "files": {
                            "b.txt": {
                                "size": 4,
                                "mtime_ns": leg_mt_ns_b,
                                "sha256": sha256_hex(b"bbbb"),
                                "executable": false
                            }
                        },
                        "subdirs": {}
                    }
                }
            }
        });
        fs::write(
            workspaces_dir(&git_dir).join("legacy.dirstate.json"),
            serde_json::to_vec(&legacy_json).unwrap(),
        )
        .unwrap();

        let mut loaded = DirstateV2::load(&git_dir, "legacy").unwrap().unwrap();
        assert_eq!(loaded.version, 2);
        assert_eq!(loaded.scan_ts_ns, 0);

        rewrite_same_mtime(&leg_a, b"zzzz", leg_mtime_a);

        let leg_b_rep = loaded
            .scan_incremental(&wt, Some(&["dir_b".to_string()]))
            .unwrap();
        assert_eq!(leg_b_rep.dirs_inspected, 1);
        assert_eq!(
            loaded.version, 2,
            "targeted scan must keep legacy version unchanged until a full scan upgrades the tree"
        );
        assert_eq!(
            loaded.scan_ts_ns, 0,
            "targeted scan on legacy v2 must keep scan_ts_ns == 0"
        );

        let leg_full_rep = loaded.scan_incremental(&wt, None).unwrap();
        assert_eq!(loaded.version, DirstateV2::FORMAT_VERSION);
        assert!(loaded.scan_ts_ns > 0);
        assert_eq!(leg_full_rep.modified, vec!["dir_a/a.txt"]);
        assert_matches_full_build(&wt, &loaded);
    }

    #[test]
    fn join_rel_normalized_splits_separators_and_guards_parent_traversal() {
        let base = Path::new("/repo/.git/worktrees/wt1");
        assert_eq!(
            join_rel_normalized(base, ""),
            PathBuf::from("/repo/.git/worktrees/wt1")
        );
        assert_eq!(
            join_rel_normalized(base, "."),
            PathBuf::from("/repo/.git/worktrees/wt1")
        );
        assert_eq!(
            join_rel_normalized(base, "refs/heads/main"),
            base.join("refs").join("heads").join("main")
        );
        assert_eq!(
            join_rel_normalized(base, r"refs\heads\./main"),
            base.join("refs").join("heads").join("main")
        );
        assert_eq!(
            join_rel_normalized(base, "../.."),
            PathBuf::from("/repo/.git")
        );
        assert_eq!(
            join_rel_normalized(base, r"..\..\objects\pack"),
            PathBuf::from("/repo/.git").join("objects").join("pack")
        );
        assert_eq!(
            join_rel_normalized(Path::new("/repo"), "../../../../etc"),
            PathBuf::from("/etc")
        );
        assert_eq!(
            join_rel_normalized(Path::new("sub"), "../../common"),
            PathBuf::from("..").join("common")
        );

        #[cfg(windows)]
        {
            use std::ffi::OsStr;

            let verbatim = Path::new(r"\\?\C:\repo\.git\worktrees\wt1");
            assert_eq!(
                join_rel_normalized(verbatim, "../..").as_os_str(),
                OsStr::new(r"\\?\C:\repo\.git")
            );
            assert_eq!(
                join_rel_normalized(verbatim, "refs/heads/main").as_os_str(),
                OsStr::new(r"\\?\C:\repo\.git\worktrees\wt1\refs\heads\main")
            );
            assert_eq!(
                join_rel_normalized(Path::new(r"\\?\C:\repo"), "../../../../etc").as_os_str(),
                OsStr::new(r"\\?\C:\etc")
            );
        }

        // Verify lightweight submodule HEAD resolution across a relative `commondir` (`../..`).
        let dir = TempDir::new().unwrap();
        let common_git = dir.path().join("common_git");
        let wt_git = common_git.join("worktrees").join("sub_wt");
        fs::create_dir_all(common_git.join("refs").join("heads")).unwrap();
        fs::create_dir_all(&wt_git).unwrap();
        let oid = "6666666666666666666666666666666666666666";
        fs::write(
            common_git.join("refs").join("heads").join("main"),
            format!("{oid}\n"),
        )
        .unwrap();
        fs::write(wt_git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(wt_git.join("commondir"), b"../..\n").unwrap();
        assert_eq!(resolve_head_lightweight(&wt_git).as_deref(), Some(oid));
    }
}
