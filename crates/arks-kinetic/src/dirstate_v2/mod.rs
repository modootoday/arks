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

use crate::atomic::{
    read_file_if_exists_retrying, remove_file_if_exists, sha256_hex, write_atomic_nosync,
};
use crate::error::KineticError;
use crate::format::{ensure_kinetic_layout, workspaces_dir};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

mod binary;
pub use binary::DirstateV2View;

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

/// Cached Git blob identity keyed by repository-relative path inside [`DirstateV2::blob_cache`].
///
/// Allows `snapshot_working_copy` to skip `fs::read` and Git ODB hashing on settled,
/// unchanged tracked files while preserving full racy-git, stat-identity, and policy safety.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedBlobEntry {
    pub oid_hex: String,
    pub mode: u32,
    pub policy_fp: u64,
    pub size: u64,
    pub mtime_ns: u128,
    pub ctime_ns: u128,
    pub ino: u64,
    pub dev: u64,
    pub kind: DirstateEntryKind,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirstateV2 {
    pub version: u32,
    #[serde(default)]
    pub scan_ts_ns: u128,
    #[serde(default = "default_racy_window_ns")]
    pub racy_window_ns: u128,
    pub root: DirMerkleNode,
    #[serde(default)]
    pub blob_scan_ts_ns: u128,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub blob_cache: BTreeMap<String, CachedBlobEntry>,
}

impl Default for DirstateV2 {
    fn default() -> Self {
        Self {
            version: Self::FORMAT_VERSION,
            scan_ts_ns: 0,
            racy_window_ns: Self::DEFAULT_RACY_WINDOW_NS,
            root: DirMerkleNode::default(),
            blob_scan_ts_ns: 0,
            blob_cache: BTreeMap::new(),
        }
    }
}

impl DirstateV2 {
    /// Current on-disk dirstate schema version (v3: full stat identity + racy-git + special entries).
    pub const FORMAT_VERSION: u32 = 3;

    /// Magic header identifying versioned SHA-256 checksum-verified binary `dirstate-v2` files.
    pub const BINARY_MAGIC: &'static [u8; 8] = b"ARKSDIR2";

    /// Binary container encoding version.
    pub const BINARY_CONTAINER_VERSION: u16 = 1;

    /// Default racy-git safety window: 25 ms (covers Windows NTFS 15.6 ms and Linux coarse clock ticks).
    pub const DEFAULT_RACY_WINDOW_NS: u128 = 25_000_000;

    /// Build a fresh `DirstateV2` by scanning `work_tree` once.
    pub fn build_full(work_tree: &Path) -> Result<(Self, DirstateScanReport), KineticError> {
        let mut ds = Self {
            version: Self::FORMAT_VERSION,
            scan_ts_ns: 0,
            racy_window_ns: Self::DEFAULT_RACY_WINDOW_NS,
            root: DirMerkleNode::default(),
            blob_scan_ts_ns: 0,
            blob_cache: BTreeMap::new(),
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

    /// Persist atomically to `.git/arks/kinetic/workspaces/<ws_id>.dirstate.bin` via
    /// [`write_atomic_nosync`] and remove any stale legacy `<ws_id>.dirstate.json` file.
    pub fn save(&self, common_dir: &Path, workspace_id: &str) -> Result<(), KineticError> {
        validate_dirstate_workspace_id(workspace_id)?;
        let dir = workspaces_dir(common_dir);
        if !dir.is_dir() {
            ensure_kinetic_layout(common_dir)?;
        }
        let bytes = self.to_binary()?;
        let bin_path = dir.join(format!("{workspace_id}.dirstate.bin"));
        write_atomic_nosync(&bin_path, &bytes)?;
        let legacy_json_path = dir.join(format!("{workspace_id}.dirstate.json"));
        let _ = remove_file_if_exists(&legacy_json_path);
        Ok(())
    }

    /// Load cached `DirstateV2` for `workspace_id` if present.
    ///
    /// Checks `<ws_id>.dirstate.bin` first (failing closed on any binary corruption or checksum
    /// mismatch), falling back to legacy `<ws_id>.dirstate.json` only when `.dirstate.bin` is
    /// absent (also failing closed on corrupt JSON or unsupported future schema versions).
    pub fn load(common_dir: &Path, workspace_id: &str) -> Result<Option<Self>, KineticError> {
        validate_dirstate_workspace_id(workspace_id)?;
        let dir = workspaces_dir(common_dir);
        let bin_path = dir.join(format!("{workspace_id}.dirstate.bin"));
        if let Some(bytes) = read_file_if_exists_retrying(&bin_path)? {
            return Ok(Some(Self::from_binary(&bytes)?));
        }
        let json_path = dir.join(format!("{workspace_id}.dirstate.json"));
        if let Some(bytes) = read_file_if_exists_retrying(&json_path)? {
            return Ok(Some(Self::from_json_bytes(&bytes)?));
        }
        Ok(None)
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
            // - A backward system-clock jump invalidates BOTH `scan_ts_ns` and `blob_scan_ts_ns`
            //   so unvisited subtrees and snapshot blob caches are forced to re-hash.
            // - An already-zero `scan_ts_ns` remains `0` until a full scan completes.
            if self.version != Self::FORMAT_VERSION
                || (self.scan_ts_ns != 0 && current_scan_ts_ns < self.scan_ts_ns)
                || (self.blob_scan_ts_ns != 0 && current_scan_ts_ns < self.blob_scan_ts_ns)
            {
                self.scan_ts_ns = 0;
                self.blob_scan_ts_ns = 0;
            }
            finalize_report(&self.root, &mut report);
            return Ok(report);
        }

        if self.blob_scan_ts_ns != 0 && current_scan_ts_ns < self.blob_scan_ts_ns {
            self.blob_scan_ts_ns = 0;
        }
        scan_dir_full(work_tree, "", &mut self.root, &mut ctx, &mut report)?;
        self.scan_ts_ns = current_scan_ts_ns;
        self.version = Self::FORMAT_VERSION;
        finalize_report(&self.root, &mut report);
        Ok(report)
    }
}

fn validate_dirstate_workspace_id(workspace_id: &str) -> Result<(), KineticError> {
    if workspace_id.is_empty()
        || workspace_id == "."
        || workspace_id == ".."
        || workspace_id.contains('/')
        || workspace_id.contains('\\')
        || workspace_id.contains("..")
        || workspace_id.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid workspace_id `{workspace_id}`"
        )));
    }
    Ok(())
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
        self.force_rehash_legacy
            || is_stat_racy_for_window(
                mt,
                ct,
                self.prev_scan_ts_ns,
                self.current_scan_ts_ns,
                self.racy_window_ns,
            )
    }
}

/// Return `true` when `(mt, ct)` cannot be trusted as settled relative to
/// `(prev_scan_ts_ns, current_scan_ts_ns, racy_window_ns)`, including missing watermarks,
/// backward system-clock jumps, and future file timestamps.
pub(crate) fn is_stat_racy_for_window(
    mt: u128,
    ct: u128,
    prev_scan_ts_ns: u128,
    current_scan_ts_ns: u128,
    racy_window_ns: u128,
) -> bool {
    if prev_scan_ts_ns == 0 || mt == 0 {
        return true;
    }
    if current_scan_ts_ns < prev_scan_ts_ns {
        return true;
    }
    let prev_cutoff = prev_scan_ts_ns.saturating_sub(racy_window_ns);
    let curr_cutoff = current_scan_ts_ns.saturating_sub(racy_window_ns);
    if mt >= prev_cutoff || mt >= curr_cutoff {
        return true;
    }
    if ct != 0 && (ct >= prev_cutoff || ct >= curr_cutoff) {
        return true;
    }
    false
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

pub(crate) fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

pub(crate) fn mtime_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[cfg(unix)]
pub(crate) fn ctime_ns(meta: &fs::Metadata) -> u128 {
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
pub(crate) fn ctime_ns(_meta: &fs::Metadata) -> u128 {
    0
}

#[cfg(unix)]
pub(crate) fn stat_ino_dev(meta: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.ino(), meta.dev())
}

#[cfg(not(unix))]
pub(crate) fn stat_ino_dev(_meta: &fs::Metadata) -> (u64, u64) {
    (0, 0)
}

#[cfg(unix)]
pub(crate) fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.mode() & 0o111 != 0
}

#[cfg(not(unix))]
pub(crate) fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn symlink_target_bytes(target: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    target.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn symlink_target_bytes(target: &Path) -> Vec<u8> {
    #[cfg(windows)]
    {
        crate::atomic::normalize_windows_symlink_target(&target.to_string_lossy()).into_bytes()
    }
    #[cfg(not(windows))]
    {
        target.to_string_lossy().as_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests;
