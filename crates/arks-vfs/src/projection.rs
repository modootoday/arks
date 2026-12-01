//! Clean-room lazy on-demand Virtual Tree Projection (`VirtualTreeFs`) backed directly
//! by `arks-store` + `InMemoryWorkspace` copy-on-write overlay.
//!
//! Serves full POSIX inode-indexed lifecycle operations (`lookup`, `forget`, `getattr`,
//! `setattr`, `readlink`, `symlink`, `mkdir`, `create`, `open_file`, `flush_file`,
//! `release_file`, `readdir`, `read`, `write`, `unlink`, `rmdir`, `rename`, `statfs`,
//! `fallocate`, `fsync`, `getxattr`, `listxattr`, `access`, `lseek`, and `commit`)
//! without checking out untouched files to disk.

use crate::error::VfsError;
use arks_hash::ObjectFormat;
use arks_kinetic::{
    InMemoryWorkspace, KineticEnvelope, KineticStore, OverlayEdit, ProvenanceHeader,
    lookup_tree_path,
};
use arks_object::{ObjectKind, Signature, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::{RepoError, Repository};
use arks_store::StoreError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// Root inode number per POSIX / FUSE convention.
pub const ROOT_INODE: u64 = 1;

/// Maximum per-file size permitted in the RAM-backed VFS projection (64 MiB).
pub const MAX_VFS_FILE_BYTES: usize = 64 * 1024 * 1024;

/// Default maximum total byte budget for [`VirtualTreeFs`]'s bounded LRU read cache (64 MiB).
pub const DEFAULT_READ_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Linux `FALLOC_FL_KEEP_SIZE` flag (`include/uapi/linux/falloc.h`).
pub const FALLOC_FL_KEEP_SIZE: u32 = 0x01;

/// POSIX `SEEK_DATA` whence constant for `lseek`.
pub const SEEK_DATA: u32 = 3;

/// POSIX `SEEK_HOLE` whence constant for `lseek`.
pub const SEEK_HOLE: u32 = 4;

/// Pluggable lazy blob hydrator for partial/promisor repositories when a tree entry's
/// blob OID is missing from the local `.git/objects` store.
pub trait BlobHydrator: Send + Sync + std::fmt::Debug {
    /// Fetch raw uncompressed Git blob payload for `oid` at repository-relative `rel_path`.
    fn hydrate_blob(&self, oid: &Oid, rel_path: &str) -> Result<Vec<u8>, VfsError>;
}

/// Node kind exposed by the virtual projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VfsNodeKind {
    Directory,
    RegularFile,
    Symlink,
}

/// POSIX-shaped metadata returned by `getattr`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VfsNodeAttr {
    pub ino: u64,
    pub kind: VfsNodeKind,
    pub size: u64,
    pub mode: u32,
}

/// Directory entry returned by `readdir`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VfsEntry {
    pub ino: u64,
    pub name: String,
    pub kind: VfsNodeKind,
}

/// Virtual filesystem statistics returned by `statfs` (`FUSE_STATFS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VfsStatFs {
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub bsize: u32,
    pub namelen: u32,
    pub frsize: u32,
}

#[derive(Debug, Clone)]
struct LruEntry {
    bytes: Vec<u8>,
    stamp: u64,
}

/// Deterministic byte-bounded LRU cache for read-through Git blob payloads.
#[derive(Debug)]
struct BoundedLruCache {
    max_bytes: usize,
    current_bytes: usize,
    next_stamp: u64,
    entries: HashMap<String, LruEntry>,
    lru_order: BTreeMap<u64, String>,
    hits: usize,
    misses: usize,
    evictions: usize,
}

impl BoundedLruCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            next_stamp: 1,
            entries: HashMap::new(),
            lru_order: BTreeMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn hits(&self) -> usize {
        self.hits
    }

    fn misses(&self) -> usize {
        self.misses
    }

    fn evictions(&self) -> usize {
        self.evictions
    }

    fn record_miss(&mut self) {
        self.misses = self.misses.saturating_add(1);
    }

    fn peek(&self, key: &str) -> Option<&[u8]> {
        self.entries.get(key).map(|e| e.bytes.as_slice())
    }

    fn get_and_touch(&mut self, key: &str) -> Option<&[u8]> {
        let entry = self.entries.get_mut(key)?;
        self.lru_order.remove(&entry.stamp);
        let stamp = self.next_stamp;
        self.next_stamp = self.next_stamp.saturating_add(1);
        entry.stamp = stamp;
        self.lru_order.insert(stamp, key.to_string());
        self.hits = self.hits.saturating_add(1);
        Some(entry.bytes.as_slice())
    }

    fn evict_lru_one(&mut self) -> bool {
        let Some((_, oldest_key)) = self.lru_order.pop_first() else {
            return false;
        };
        if let Some(removed) = self.entries.remove(&oldest_key) {
            self.current_bytes = self.current_bytes.saturating_sub(removed.bytes.len());
            self.evictions = self.evictions.saturating_add(1);
        }
        true
    }

    fn insert(&mut self, key: String, bytes: Vec<u8>) {
        self.remove(&key);
        let entry_len = bytes.len();
        if self.max_bytes == 0 || entry_len > self.max_bytes {
            return;
        }
        while self.current_bytes.saturating_add(entry_len) > self.max_bytes {
            if !self.evict_lru_one() {
                break;
            }
        }
        if self.current_bytes.saturating_add(entry_len) <= self.max_bytes {
            let stamp = self.next_stamp;
            self.next_stamp = self.next_stamp.saturating_add(1);
            self.current_bytes = self.current_bytes.saturating_add(entry_len);
            self.lru_order.insert(stamp, key.clone());
            self.entries.insert(key, LruEntry { bytes, stamp });
        }
    }

    fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        if self.max_bytes == 0 {
            while self.evict_lru_one() {}
            return;
        }
        while self.current_bytes > self.max_bytes {
            if !self.evict_lru_one() {
                break;
            }
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some(old) = self.entries.remove(key) {
            self.lru_order.remove(&old.stamp);
            self.current_bytes = self.current_bytes.saturating_sub(old.bytes.len());
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.current_bytes = 0;
    }
}

#[derive(Debug, Clone)]
struct DetachedNode {
    mode: TreeMode,
    bytes: Vec<u8>,
}

impl DetachedNode {
    fn attr(&self, ino: u64) -> VfsNodeAttr {
        let (kind, posix_mode) = match self.mode {
            TreeMode::Executable => (VfsNodeKind::RegularFile, 0o100_755),
            TreeMode::Symlink => (VfsNodeKind::Symlink, 0o120_777),
            _ => (VfsNodeKind::RegularFile, 0o100_644),
        };
        VfsNodeAttr {
            ino,
            kind,
            size: self.bytes.len() as u64,
            mode: posix_mode,
        }
    }
}

/// Lazy read-through Virtual Filesystem projection over a Git commit + CoW overlay.
#[derive(Debug)]
pub struct VirtualTreeFs {
    ws: InMemoryWorkspace,
    next_ino: u64,
    path_to_ino: HashMap<String, u64>,
    ino_to_path: HashMap<u64, String>,
    /// Explicitly created or active virtual directories (normalized rel paths).
    virtual_dirs: BTreeSet<String>,
    /// Directories explicitly removed via `rmdir` or renamed away (normalized rel paths).
    deleted_dirs: BTreeSet<String>,
    /// Inode kernel lookup refcounts (`ROOT_INODE` is pinned forever).
    lookup_refs: HashMap<u64, u64>,
    /// Active open file handles (`fh -> ino`).
    open_handles: HashMap<u64, u64>,
    /// Unlinked or overwritten inodes kept alive while open handles or lookup refs remain.
    detached_nodes: HashMap<u64, DetachedNode>,
    /// Next monotonic file handle identifier (starts at `1`).
    next_fh: u64,
    /// Deterministic byte-bounded LRU cache for read-through blobs.
    read_cache: BoundedLruCache,
    /// Optional lazy blob hydrator for partial/promisor repositories.
    blob_hydrator: Option<Arc<dyn BlobHydrator>>,
    /// Counter of lazy object reads performed from `arks-store`.
    pub lazy_fetches: usize,
    /// Counter of lazy blob hydrations satisfied via [`BlobHydrator`].
    pub lazy_hydrations: usize,
}

impl VirtualTreeFs {
    /// Mount a virtual tree projection rooted at `base_commit_oid` in `O(1)` time.
    pub fn open(
        repo: &Repository,
        workspace_id: impl Into<String>,
        base_commit_oid: Oid,
    ) -> Result<Self, VfsError> {
        let ws = InMemoryWorkspace::spawn(repo, workspace_id, base_commit_oid)?;
        let mut path_to_ino = HashMap::new();
        let mut ino_to_path = HashMap::new();
        let mut lookup_refs = HashMap::new();
        path_to_ino.insert(String::new(), ROOT_INODE);
        ino_to_path.insert(ROOT_INODE, String::new());
        lookup_refs.insert(ROOT_INODE, 1);
        Ok(Self {
            ws,
            next_ino: ROOT_INODE + 1,
            path_to_ino,
            ino_to_path,
            virtual_dirs: BTreeSet::new(),
            deleted_dirs: BTreeSet::new(),
            lookup_refs,
            open_handles: HashMap::new(),
            detached_nodes: HashMap::new(),
            next_fh: 1,
            read_cache: BoundedLruCache::new(DEFAULT_READ_CACHE_MAX_BYTES),
            blob_hydrator: None,
            lazy_fetches: 0,
            lazy_hydrations: 0,
        })
    }

    /// Configure the maximum byte capacity of the bounded LRU read cache.
    pub fn with_read_cache_max_bytes(mut self, max_bytes: usize) -> Self {
        self.read_cache.set_max_bytes(max_bytes);
        self
    }

    /// Dynamically adjust the maximum byte capacity of the bounded LRU read cache,
    /// immediately evicting least-recently-used entries if current usage exceeds `max_bytes`.
    pub fn set_read_cache_max_bytes(&mut self, max_bytes: usize) {
        self.read_cache.set_max_bytes(max_bytes);
    }

    /// Attach a lazy ODB blob hydrator for partial/promisor repositories.
    pub fn with_blob_hydrator(mut self, hydrator: Arc<dyn BlobHydrator>) -> Self {
        self.blob_hydrator = Some(hydrator);
        self
    }

    /// Current total payload bytes stored in the bounded LRU read cache.
    pub fn read_cache_bytes(&self) -> usize {
        self.read_cache.current_bytes()
    }

    /// Configured maximum byte budget for the bounded LRU read cache.
    pub fn read_cache_max_bytes(&self) -> usize {
        self.read_cache.max_bytes()
    }

    /// Number of blob entries currently resident in the bounded LRU read cache.
    pub fn read_cache_len(&self) -> usize {
        self.read_cache.len()
    }

    /// Total read cache hits since [`VirtualTreeFs::open`].
    pub fn read_cache_hits(&self) -> usize {
        self.read_cache.hits()
    }

    /// Total read cache misses since [`VirtualTreeFs::open`].
    pub fn read_cache_misses(&self) -> usize {
        self.read_cache.misses()
    }

    /// Total capacity-driven LRU evictions since [`VirtualTreeFs::open`].
    pub fn read_cache_evictions(&self) -> usize {
        self.read_cache.evictions()
    }

    pub fn workspace(&self) -> &InMemoryWorkspace {
        &self.ws
    }

    fn intern_inode(&mut self, rel_path: &str) -> u64 {
        if let Some(&ino) = self.path_to_ino.get(rel_path) {
            return ino;
        }
        let ino = self.next_ino;
        self.next_ino = self.next_ino.saturating_add(1);
        self.path_to_ino.insert(rel_path.to_string(), ino);
        self.ino_to_path.insert(ino, rel_path.to_string());
        ino
    }

    fn bump_lookup_ref(&mut self, ino: u64) {
        if ino == ROOT_INODE {
            return;
        }
        let count = self.lookup_refs.entry(ino).or_insert(0);
        *count = count.saturating_add(1);
    }

    fn has_open_handle(&self, ino: u64) -> bool {
        self.open_handles.values().any(|&bound| bound == ino)
    }

    fn alloc_handle(&mut self, ino: u64) -> u64 {
        let fh = self.next_fh;
        self.next_fh = self.next_fh.saturating_add(1);
        self.open_handles.insert(fh, ino);
        fh
    }

    fn try_reclaim_detached_inode(&mut self, ino: u64) {
        if ino == ROOT_INODE || self.inode_lookup_count(ino) > 0 || self.has_open_handle(ino) {
            return;
        }
        let is_detached = self.detached_nodes.contains_key(&ino)
            || self
                .ino_to_path
                .get(&ino)
                .is_some_and(|path| self.path_to_ino.get(path) != Some(&ino));
        if is_detached {
            self.detached_nodes.remove(&ino);
            self.ino_to_path.remove(&ino);
        }
    }

    fn snapshot_detached_if_open(
        &mut self,
        repo: &Repository,
        rel_path: &str,
        attr: &VfsNodeAttr,
    ) -> Result<(), VfsError> {
        if attr.kind == VfsNodeKind::Directory || !self.has_open_handle(attr.ino) {
            return Ok(());
        }
        let bytes = self.read_full_path(repo, rel_path)?;
        let mode = tree_mode_from_attr(attr);
        self.detached_nodes
            .insert(attr.ino, DetachedNode { mode, bytes });
        Ok(())
    }

    fn detach_path(&mut self, rel_path: &str) {
        if let Some(ino) = self.path_to_ino.remove(rel_path) {
            self.try_reclaim_detached_inode(ino);
        }
    }

    fn remap_inode_path(&mut self, old_path: &str, new_path: &str) {
        if let Some(ino) = self.path_to_ino.remove(old_path) {
            self.path_to_ino.insert(new_path.to_string(), ino);
            self.ino_to_path.insert(ino, new_path.to_string());
        }
    }

    fn resolve_live_path(&self, ino: u64) -> Result<String, VfsError> {
        if ino == ROOT_INODE {
            return Ok(String::new());
        }
        let path = self
            .ino_to_path
            .get(&ino)
            .ok_or_else(|| VfsError::NotFound(format!("inode {ino}")))?;
        if self.path_to_ino.get(path) != Some(&ino) {
            return Err(VfsError::NotFound(format!("inode {ino}")));
        }
        Ok(path.clone())
    }

    fn ensure_directory_inode(&mut self, repo: &Repository, ino: u64) -> Result<String, VfsError> {
        let path = self.resolve_live_path(ino)?;
        let attr = self.getattr_path(repo, &path)?;
        if attr.kind != VfsNodeKind::Directory {
            return Err(VfsError::NotDirectory(path));
        }
        Ok(path)
    }

    fn is_virtual_dir_path(&self, norm: &str) -> bool {
        if self.virtual_dirs.contains(norm) {
            return true;
        }
        let dir_prefix = format!("{norm}/");
        self.virtual_dirs.iter().any(|d| d.starts_with(&dir_prefix))
            || self
                .ws
                .overlay
                .iter()
                .any(|(p, e)| p.starts_with(&dir_prefix) && !matches!(e, OverlayEdit::Delete))
    }

    fn is_shadowed_by_deleted_or_file_ancestor(&self, norm: &str) -> bool {
        if self.deleted_dirs.contains(norm) {
            return true;
        }
        let mut cursor = norm;
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            if self.deleted_dirs.contains(parent)
                || matches!(self.ws.overlay.get(parent), Some(OverlayEdit::Put { .. }))
            {
                return true;
            }
            cursor = parent;
        }
        false
    }

    fn path_exists(&mut self, repo: &Repository, norm: &str) -> Result<bool, VfsError> {
        match self.getattr_path(repo, norm) {
            Ok(_) => Ok(true),
            Err(VfsError::NotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn path_for_inode(&self, ino: u64) -> Option<&str> {
        self.ino_to_path.get(&ino).map(String::as_str)
    }

    /// Return current kernel lookup reference count for `ino` (`ROOT_INODE` is pinned >= 1).
    pub fn inode_lookup_count(&self, ino: u64) -> u64 {
        self.lookup_refs.get(&ino).copied().unwrap_or(0)
    }

    /// Decrement kernel lookup reference count for `ino` (`FUSE_FORGET`), reclaiming
    /// detached non-root inode bindings once refcount and open handle counts reach 0.
    pub fn forget(&mut self, ino: u64, nlookup: u64) {
        if ino == ROOT_INODE {
            return;
        }
        let remaining = match self.lookup_refs.get_mut(&ino) {
            Some(count) => {
                *count = count.saturating_sub(nlookup);
                *count
            }
            None => 0,
        };
        if remaining == 0 {
            self.lookup_refs.remove(&ino);
            self.try_reclaim_detached_inode(ino);
        }
    }

    /// Open a regular file or symlink inode and allocate a monotonic file handle (`FUSE_OPEN`).
    pub fn open_file(&mut self, repo: &Repository, ino: u64) -> Result<u64, VfsError> {
        if let Some(kind) = self.detached_nodes.get(&ino).map(|d| d.attr(ino).kind) {
            if kind == VfsNodeKind::Directory {
                return Err(VfsError::IsDirectory(format!("inode {ino}")));
            }
            return Ok(self.alloc_handle(ino));
        }
        let path = self.resolve_live_path(ino)?;
        let attr = self.getattr_path(repo, &path)?;
        if attr.kind == VfsNodeKind::Directory {
            return Err(VfsError::IsDirectory(path));
        }
        Ok(self.alloc_handle(ino))
    }

    /// Flush an open file handle (`FUSE_FLUSH`), verifying that `fh` is bound to `ino`.
    pub fn flush_file(&self, ino: u64, fh: u64) -> Result<(), VfsError> {
        if self.open_handles.get(&fh) == Some(&ino) {
            Ok(())
        } else {
            Err(VfsError::InvalidArgument(format!(
                "unknown or mismatched file handle {fh} for inode {ino}"
            )))
        }
    }

    /// Release an open file handle (`FUSE_RELEASE`), reclaiming detached inodes if unreferenced.
    pub fn release_file(&mut self, ino: u64, fh: u64) -> Result<(), VfsError> {
        if self.open_handles.get(&fh) != Some(&ino) {
            return Err(VfsError::InvalidArgument(format!(
                "unknown or mismatched file handle {fh} for inode {ino}"
            )));
        }
        self.open_handles.remove(&fh);
        self.try_reclaim_detached_inode(ino);
        Ok(())
    }

    /// Number of currently open file handles across the virtual tree.
    pub fn open_handle_count(&self) -> usize {
        self.open_handles.len()
    }

    /// Resolve a child name under `parent_ino` and return its attributes (`FUSE_LOOKUP`).
    pub fn lookup(
        &mut self,
        repo: &Repository,
        parent_ino: u64,
        name: &str,
    ) -> Result<VfsNodeAttr, VfsError> {
        validate_entry_name(name)?;
        let parent_path = self.ensure_directory_inode(repo, parent_ino)?;
        let child_path = join_child_path(&parent_path, name);
        let attr = self.getattr_path(repo, &child_path)?;
        self.bump_lookup_ref(attr.ino);
        Ok(attr)
    }

    /// Inspect metadata for an inode lazily (`FUSE_GETATTR`).
    pub fn getattr(&mut self, repo: &Repository, ino: u64) -> Result<VfsNodeAttr, VfsError> {
        if let Some(detached) = self.detached_nodes.get(&ino) {
            return Ok(detached.attr(ino));
        }
        let path = self.resolve_live_path(ino)?;
        self.getattr_path(repo, &path)
    }

    /// Inspect metadata by repository-relative path (empty string = root directory).
    pub fn getattr_path(&mut self, repo: &Repository, rel: &str) -> Result<VfsNodeAttr, VfsError> {
        if rel.is_empty() {
            return Ok(VfsNodeAttr {
                ino: ROOT_INODE,
                kind: VfsNodeKind::Directory,
                size: 0,
                mode: 0o040_755,
            });
        }
        let norm = InMemoryWorkspace::normalize_path(rel)
            .map_err(|e| VfsError::InvalidArgument(e.to_string()))?;

        if let Some(OverlayEdit::Put { mode, bytes }) = self.ws.overlay.get(&norm).cloned() {
            let ino = self.intern_inode(&norm);
            let posix_mode = if mode == "100755" {
                0o100_755
            } else if mode == "120000" {
                0o120_777
            } else {
                0o100_644
            };
            let kind = if mode == "120000" {
                VfsNodeKind::Symlink
            } else {
                VfsNodeKind::RegularFile
            };
            return Ok(VfsNodeAttr {
                ino,
                kind,
                size: bytes.len() as u64,
                mode: posix_mode,
            });
        }

        // Check explicit or implicit newly created virtual directories before base-tree/delete check
        // so unlinking a base file and replacing it with `mkdir` at the same path works cleanly.
        if self.is_virtual_dir_path(&norm) {
            let ino = self.intern_inode(&norm);
            return Ok(VfsNodeAttr {
                ino,
                kind: VfsNodeKind::Directory,
                size: 0,
                mode: 0o040_755,
            });
        }

        if matches!(self.ws.overlay.get(&norm), Some(OverlayEdit::Delete)) {
            return Err(VfsError::NotFound(norm));
        }

        if self.is_shadowed_by_deleted_or_file_ancestor(&norm) {
            return Err(VfsError::NotFound(norm));
        }

        let oid_kind = oid_kind_of(repo);
        let root_tree = Oid::from_hex(&self.ws.base_tree_oid)?;
        let Some((mode, oid)) = lookup_tree_path(repo, oid_kind, root_tree, &norm)? else {
            return Err(VfsError::NotFound(norm));
        };
        let ino = self.intern_inode(&norm);
        if mode.is_tree() || mode == TreeMode::Gitlink {
            Ok(VfsNodeAttr {
                ino,
                kind: VfsNodeKind::Directory,
                size: 0,
                mode: 0o040_755,
            })
        } else {
            let bytes = self.load_blob_cached(repo, &norm, &oid)?;
            let (kind, posix_mode) = match mode {
                TreeMode::Executable => (VfsNodeKind::RegularFile, 0o100_755),
                TreeMode::Symlink => (VfsNodeKind::Symlink, 0o120_777),
                _ => (VfsNodeKind::RegularFile, 0o100_644),
            };
            Ok(VfsNodeAttr {
                ino,
                kind,
                size: bytes.len() as u64,
                mode: posix_mode,
            })
        }
    }

    /// Update file size (truncate/extend) and/or executable mode bits (`FUSE_SETATTR`).
    pub fn setattr(
        &mut self,
        repo: &Repository,
        ino: u64,
        size: Option<u64>,
        mode: Option<u32>,
    ) -> Result<VfsNodeAttr, VfsError> {
        if let Some(detached) = self.detached_nodes.get_mut(&ino) {
            let attr = detached.attr(ino);
            match attr.kind {
                VfsNodeKind::Directory => {
                    if size.is_some() {
                        return Err(VfsError::IsDirectory(format!("inode {ino}")));
                    }
                    return Ok(attr);
                }
                VfsNodeKind::Symlink => {
                    if size.is_some() {
                        return Err(VfsError::InvalidArgument(format!(
                            "cannot resize symlink inode {ino}"
                        )));
                    }
                    return Ok(attr);
                }
                VfsNodeKind::RegularFile => {
                    if size.is_none() && mode.is_none() {
                        return Ok(attr);
                    }
                    if let Some(new_size) = size {
                        let target_len = validate_vfs_file_size(new_size)?;
                        detached.bytes.resize(target_len, 0);
                    }
                    if let Some(new_mode) = mode {
                        detached.mode = if new_mode & 0o111 != 0 {
                            TreeMode::Executable
                        } else {
                            TreeMode::File
                        };
                    }
                    return Ok(detached.attr(ino));
                }
            }
        }
        let path = self.resolve_live_path(ino)?;
        let attr = self.getattr_path(repo, &path)?;
        match attr.kind {
            VfsNodeKind::Directory => {
                if size.is_some() {
                    return Err(VfsError::IsDirectory(path));
                }
                Ok(attr)
            }
            VfsNodeKind::Symlink => {
                if size.is_some() {
                    return Err(VfsError::InvalidArgument(format!(
                        "cannot resize symlink `{path}`"
                    )));
                }
                Ok(attr)
            }
            VfsNodeKind::RegularFile => {
                if size.is_none() && mode.is_none() {
                    return Ok(attr);
                }
                let target_len = match size {
                    Some(new_size) => Some(validate_vfs_file_size(new_size)?),
                    None => None,
                };
                let mut buf = self.read_full_path(repo, &path)?;
                if let Some(target_len) = target_len {
                    buf.resize(target_len, 0);
                }
                let effective_mode = mode.unwrap_or(attr.mode);
                let (tree_mode, posix_mode) = if effective_mode & 0o111 != 0 {
                    (TreeMode::Executable, 0o100_755)
                } else {
                    (TreeMode::File, 0o100_644)
                };
                let new_len = buf.len() as u64;
                self.ws.write_file(&path, buf, tree_mode)?;
                self.read_cache.remove(&path);
                Ok(VfsNodeAttr {
                    ino: attr.ino,
                    kind: VfsNodeKind::RegularFile,
                    size: new_len,
                    mode: posix_mode,
                })
            }
        }
    }

    /// Read raw target bytes of a symbolic link inode (`FUSE_READLINK`).
    pub fn readlink(&mut self, repo: &Repository, ino: u64) -> Result<Vec<u8>, VfsError> {
        if let Some(detached) = self.detached_nodes.get(&ino) {
            if detached.mode != TreeMode::Symlink {
                return Err(VfsError::InvalidArgument(format!(
                    "inode {ino} is not a symlink"
                )));
            }
            return Ok(detached.bytes.clone());
        }
        let path = self.resolve_live_path(ino)?;
        let attr = self.getattr_path(repo, &path)?;
        if attr.kind != VfsNodeKind::Symlink {
            return Err(VfsError::InvalidArgument(format!(
                "`{path}` is not a symlink"
            )));
        }
        self.read_full_path(repo, &path)
    }

    /// Create a symbolic link under `parent_ino` (`FUSE_SYMLINK`).
    pub fn symlink(
        &mut self,
        repo: &Repository,
        parent_ino: u64,
        name: &str,
        target: &[u8],
    ) -> Result<VfsNodeAttr, VfsError> {
        validate_entry_name(name)?;
        if target.is_empty() || target.contains(&0) {
            return Err(VfsError::InvalidArgument("invalid symlink target".into()));
        }
        let parent_path = self.ensure_directory_inode(repo, parent_ino)?;
        let child_path = join_child_path(&parent_path, name);
        if self.path_exists(repo, &child_path)? {
            return Err(VfsError::AlreadyExists(child_path));
        }
        self.virtual_dirs.remove(&child_path);
        self.deleted_dirs.remove(&child_path);
        self.ws
            .write_file(&child_path, target.to_vec(), TreeMode::Symlink)?;
        self.read_cache.remove(&child_path);
        let ino = self.intern_inode(&child_path);
        self.bump_lookup_ref(ino);
        Ok(VfsNodeAttr {
            ino,
            kind: VfsNodeKind::Symlink,
            size: target.len() as u64,
            mode: 0o120_777,
        })
    }

    /// Create an empty virtual directory under `parent_ino` (`FUSE_MKDIR`).
    pub fn mkdir(
        &mut self,
        repo: &Repository,
        parent_ino: u64,
        name: &str,
    ) -> Result<VfsNodeAttr, VfsError> {
        validate_entry_name(name)?;
        let parent_path = self.ensure_directory_inode(repo, parent_ino)?;
        let child_path = join_child_path(&parent_path, name);
        if self.path_exists(repo, &child_path)? {
            return Err(VfsError::AlreadyExists(child_path));
        }
        self.deleted_dirs.remove(&child_path);
        self.virtual_dirs.insert(child_path.clone());
        let ino = self.intern_inode(&child_path);
        self.bump_lookup_ref(ino);
        Ok(VfsNodeAttr {
            ino,
            kind: VfsNodeKind::Directory,
            size: 0,
            mode: 0o040_755,
        })
    }

    /// Atomically create a new regular file and open a file handle (`FUSE_CREATE`).
    pub fn create(
        &mut self,
        repo: &Repository,
        parent_ino: u64,
        name: &str,
        mode: u32,
    ) -> Result<(VfsNodeAttr, u64), VfsError> {
        validate_entry_name(name)?;
        let parent_path = self.ensure_directory_inode(repo, parent_ino)?;
        let child_path = join_child_path(&parent_path, name);
        if self.path_exists(repo, &child_path)? {
            return Err(VfsError::AlreadyExists(child_path));
        }
        let (tree_mode, posix_mode) = if mode & 0o111 != 0 {
            (TreeMode::Executable, 0o100_755)
        } else {
            (TreeMode::File, 0o100_644)
        };
        self.virtual_dirs.remove(&child_path);
        self.deleted_dirs.remove(&child_path);
        self.ws.write_file(&child_path, Vec::new(), tree_mode)?;
        self.read_cache.remove(&child_path);
        let ino = self.intern_inode(&child_path);
        self.bump_lookup_ref(ino);
        let fh = self.alloc_handle(ino);
        Ok((
            VfsNodeAttr {
                ino,
                kind: VfsNodeKind::RegularFile,
                size: 0,
                mode: posix_mode,
            },
            fh,
        ))
    }

    /// Remove a regular file or symbolic link entry under `parent_ino` (`FUSE_UNLINK`).
    pub fn unlink(
        &mut self,
        repo: &Repository,
        parent_ino: u64,
        name: &str,
    ) -> Result<(), VfsError> {
        validate_entry_name(name)?;
        let parent_path = self.ensure_directory_inode(repo, parent_ino)?;
        let child_path = join_child_path(&parent_path, name);
        let attr = self.getattr_path(repo, &child_path)?;
        if attr.kind == VfsNodeKind::Directory {
            return Err(VfsError::IsDirectory(child_path));
        }
        self.snapshot_detached_if_open(repo, &child_path, &attr)?;
        self.ws.delete_file(&child_path)?;
        self.read_cache.remove(&child_path);
        self.detach_path(&child_path);
        Ok(())
    }

    /// Remove an empty directory entry under `parent_ino` (`FUSE_RMDIR`).
    pub fn rmdir(
        &mut self,
        repo: &Repository,
        parent_ino: u64,
        name: &str,
    ) -> Result<(), VfsError> {
        validate_entry_name(name)?;
        let parent_path = self.ensure_directory_inode(repo, parent_ino)?;
        let child_path = join_child_path(&parent_path, name);
        let attr = self.getattr_path(repo, &child_path)?;
        if attr.kind != VfsNodeKind::Directory {
            return Err(VfsError::NotDirectory(child_path));
        }
        let entries = self.readdir(repo, attr.ino)?;
        if !entries.is_empty() {
            return Err(VfsError::DirectoryNotEmpty(child_path));
        }
        self.virtual_dirs.remove(&child_path);
        self.deleted_dirs.insert(child_path.clone());
        self.detach_path(&child_path);
        Ok(())
    }

    /// Atomically rename a file, symlink, or directory subtree (`FUSE_RENAME`).
    pub fn rename(
        &mut self,
        repo: &Repository,
        old_parent_ino: u64,
        old_name: &str,
        new_parent_ino: u64,
        new_name: &str,
    ) -> Result<(), VfsError> {
        validate_entry_name(old_name)?;
        validate_entry_name(new_name)?;
        let old_parent_path = self.ensure_directory_inode(repo, old_parent_ino)?;
        let new_parent_path = self.ensure_directory_inode(repo, new_parent_ino)?;
        let old_path = join_child_path(&old_parent_path, old_name);
        let new_path = join_child_path(&new_parent_path, new_name);

        let src_attr = self.getattr_path(repo, &old_path)?;
        if old_path == new_path {
            return Ok(());
        }
        if src_attr.kind == VfsNodeKind::Directory && new_path.starts_with(&format!("{old_path}/"))
        {
            return Err(VfsError::InvalidArgument(format!(
                "cannot rename directory `{old_path}` into its own descendant `{new_path}`"
            )));
        }

        let dst_attr_opt = match self.getattr_path(repo, &new_path) {
            Ok(a) => Some(a),
            Err(VfsError::NotFound(_)) => None,
            Err(e) => return Err(e),
        };
        if let Some(dst_attr) = &dst_attr_opt {
            match (src_attr.kind, dst_attr.kind) {
                (VfsNodeKind::Directory, VfsNodeKind::Directory) => {
                    let dst_entries = self.readdir(repo, dst_attr.ino)?;
                    if !dst_entries.is_empty() {
                        return Err(VfsError::DirectoryNotEmpty(new_path));
                    }
                }
                (VfsNodeKind::Directory, _) => {
                    return Err(VfsError::NotDirectory(new_path));
                }
                (_, VfsNodeKind::Directory) => {
                    return Err(VfsError::IsDirectory(new_path));
                }
                _ => {}
            }
        }

        if src_attr.kind == VfsNodeKind::Directory {
            let mut files: Vec<(String, TreeMode, Vec<u8>)> = Vec::new();
            let mut subdirs: Vec<String> = Vec::new();
            self.collect_live_subtree(repo, &old_path, "", &mut files, &mut subdirs)?;

            if dst_attr_opt.is_some() {
                self.detach_path(&new_path);
            }
            self.deleted_dirs.remove(&new_path);
            self.virtual_dirs.insert(new_path.clone());

            for rel_sub in &subdirs {
                let old_sub = join_child_path(&old_path, rel_sub);
                let new_sub = join_child_path(&new_path, rel_sub);
                self.deleted_dirs.remove(&new_sub);
                self.virtual_dirs.insert(new_sub);
                self.virtual_dirs.remove(&old_sub);
                self.deleted_dirs.insert(old_sub);
            }

            for (rel_file, mode, bytes) in files {
                let old_file = join_child_path(&old_path, &rel_file);
                let new_file = join_child_path(&new_path, &rel_file);
                self.deleted_dirs.remove(&new_file);
                self.virtual_dirs.remove(&new_file);
                self.ws.write_file(&new_file, bytes, mode)?;
                self.ws.delete_file(&old_file)?;
                self.read_cache.remove(&old_file);
                self.read_cache.remove(&new_file);
            }

            self.virtual_dirs.remove(&old_path);
            self.deleted_dirs.insert(old_path.clone());

            let old_prefix = format!("{old_path}/");
            let to_remap: Vec<(String, u64)> = self
                .path_to_ino
                .iter()
                .filter(|(p, _)| p.starts_with(&old_prefix))
                .map(|(p, &ino)| (p.clone(), ino))
                .collect();
            for (p, ino) in to_remap {
                self.path_to_ino.remove(&p);
                if let Some(suffix) = p.strip_prefix(&old_prefix) {
                    let remapped = format!("{new_path}/{suffix}");
                    self.detach_path(&remapped);
                    self.path_to_ino.insert(remapped.clone(), ino);
                    self.ino_to_path.insert(ino, remapped);
                }
            }
            self.remap_inode_path(&old_path, &new_path);
        } else {
            let bytes = self.read_full_path(repo, &old_path)?;
            let tree_mode = tree_mode_from_attr(&src_attr);
            if let Some(dst_attr) = &dst_attr_opt {
                self.snapshot_detached_if_open(repo, &new_path, dst_attr)?;
                self.detach_path(&new_path);
            }
            self.virtual_dirs.remove(&new_path);
            self.deleted_dirs.remove(&new_path);
            self.ws.write_file(&new_path, bytes, tree_mode)?;
            self.ws.delete_file(&old_path)?;
            self.read_cache.remove(&old_path);
            self.read_cache.remove(&new_path);
            self.remap_inode_path(&old_path, &new_path);
        }

        Ok(())
    }

    /// Return virtual filesystem statistics (`FUSE_STATFS`).
    pub fn statfs(&self) -> VfsStatFs {
        let used_files = self.ino_to_path.len() as u64;
        let overlay_bytes: u64 = self
            .ws
            .overlay
            .values()
            .map(|edit| match edit {
                OverlayEdit::Put { bytes, .. } => bytes.len() as u64,
                OverlayEdit::Delete => 0,
            })
            .sum::<u64>()
            .saturating_add(
                self.detached_nodes
                    .values()
                    .map(|node| node.bytes.len() as u64)
                    .sum(),
            );
        let total_blocks: u64 = 1_048_576;
        let used_blocks = overlay_bytes.div_ceil(4096);
        let free_blocks = total_blocks.saturating_sub(used_blocks).max(1);
        let total_files: u64 = 1_048_576;
        let free_files = total_files.saturating_sub(used_files).max(1);
        VfsStatFs {
            blocks: total_blocks,
            bfree: free_blocks,
            bavail: free_blocks,
            files: total_files,
            ffree: free_files,
            bsize: 4096,
            namelen: 255,
            frsize: 4096,
        }
    }

    /// List entries of a directory inode lazily (merging base Git tree + RAM overlay + virtual dirs).
    pub fn readdir(&mut self, repo: &Repository, dir_ino: u64) -> Result<Vec<VfsEntry>, VfsError> {
        let dir_path = self.ensure_directory_inode(repo, dir_ino)?;
        let oid_kind = oid_kind_of(repo);
        let root_tree = Oid::from_hex(&self.ws.base_tree_oid)?;

        let mut merged: BTreeMap<String, VfsNodeKind> = BTreeMap::new();
        let tree_oid_opt = if dir_path.is_empty() {
            Some(root_tree)
        } else {
            lookup_tree_path(repo, oid_kind, root_tree, &dir_path)?
                .and_then(|(m, o)| if m.is_tree() { Some(o) } else { None })
        };

        if let Some(toid) = tree_oid_opt {
            let raw = repo.get_object(&toid)?;
            if raw.kind == ObjectKind::Tree {
                let tree = Tree::decode(&raw.payload, oid_kind)?;
                for e in tree.entries {
                    let child_path = join_child_path(&dir_path, &e.name);
                    if (e.mode.is_tree() || e.mode == TreeMode::Gitlink)
                        && self.deleted_dirs.contains(&child_path)
                    {
                        continue;
                    }
                    let kind = if e.mode.is_tree() || e.mode == TreeMode::Gitlink {
                        VfsNodeKind::Directory
                    } else if e.mode == TreeMode::Symlink {
                        VfsNodeKind::Symlink
                    } else {
                        VfsNodeKind::RegularFile
                    };
                    merged.insert(e.name, kind);
                }
            }
        }

        // Overlay mutations onto directory listing.
        let prefix = if dir_path.is_empty() {
            String::new()
        } else {
            format!("{dir_path}/")
        };
        for (p, edit) in &self.ws.overlay {
            let Some(rest) = p.strip_prefix(&prefix) else {
                continue;
            };
            if let Some((first_seg, _)) = rest.split_once('/') {
                if !matches!(edit, OverlayEdit::Delete) {
                    merged.insert(first_seg.to_string(), VfsNodeKind::Directory);
                }
            } else {
                match edit {
                    OverlayEdit::Delete => {
                        merged.remove(rest);
                    }
                    OverlayEdit::Put { mode, .. } => {
                        let k = if mode == "120000" {
                            VfsNodeKind::Symlink
                        } else {
                            VfsNodeKind::RegularFile
                        };
                        merged.insert(rest.to_string(), k);
                    }
                }
            }
        }

        // Explicit virtual directories (including empty directories created via `mkdir`).
        for vdir in &self.virtual_dirs {
            let Some(rest) = vdir.strip_prefix(&prefix) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            let first_seg = rest.split_once('/').map_or(rest, |(first, _)| first);
            merged.insert(first_seg.to_string(), VfsNodeKind::Directory);
        }

        let mut out = Vec::with_capacity(merged.len());
        for (name, kind) in merged {
            let child_path = join_child_path(&dir_path, &name);
            let ino = self.intern_inode(&child_path);
            out.push(VfsEntry { ino, name, kind });
        }
        Ok(out)
    }

    /// Lazy slice read of `size` bytes starting at `offset` from inode `ino` (`FUSE_READ`).
    pub fn read(
        &mut self,
        repo: &Repository,
        ino: u64,
        offset: u64,
        size: usize,
    ) -> Result<Vec<u8>, VfsError> {
        if let Some(detached) = self.detached_nodes.get(&ino) {
            if detached.attr(ino).kind == VfsNodeKind::Directory {
                return Err(VfsError::IsDirectory(format!("inode {ino}")));
            }
            return Ok(slice_read_bytes(&detached.bytes, offset, size));
        }
        let path = self.resolve_live_path(ino)?;
        let data = self.read_full_path(repo, &path)?;
        Ok(slice_read_bytes(&data, offset, size))
    }

    /// Copy-on-write slice write at `offset` into inode `ino` (strictly in RAM overlay, `FUSE_WRITE`).
    pub fn write(
        &mut self,
        repo: &Repository,
        ino: u64,
        offset: u64,
        data: &[u8],
    ) -> Result<usize, VfsError> {
        if let Some(detached) = self.detached_nodes.get_mut(&ino) {
            let attr = detached.attr(ino);
            match attr.kind {
                VfsNodeKind::Directory => {
                    return Err(VfsError::IsDirectory(format!("inode {ino}")));
                }
                VfsNodeKind::Symlink => {
                    return Err(VfsError::InvalidArgument(format!(
                        "cannot write into symlink inode {ino}"
                    )));
                }
                VfsNodeKind::RegularFile => {}
            }
            let (off, end) = validate_vfs_write_range(offset, data.len())?;
            if detached.bytes.len() < end {
                detached.bytes.resize(end, 0);
            }
            detached.bytes[off..end].copy_from_slice(data);
            return Ok(data.len());
        }
        let path = self.resolve_live_path(ino)?;
        let attr = self.getattr_path(repo, &path)?;
        match attr.kind {
            VfsNodeKind::Directory => return Err(VfsError::IsDirectory(path)),
            VfsNodeKind::Symlink => {
                return Err(VfsError::InvalidArgument(format!(
                    "cannot write into symlink `{path}`"
                )));
            }
            VfsNodeKind::RegularFile => {}
        }
        let (off, end) = validate_vfs_write_range(offset, data.len())?;
        let mode = if attr.mode & 0o111 != 0 {
            TreeMode::Executable
        } else {
            TreeMode::File
        };
        let mut buf = self.read_full_path(repo, &path)?;
        if buf.len() < end {
            buf.resize(end, 0);
        }
        buf[off..end].copy_from_slice(data);
        self.ws.write_file(&path, buf, mode)?;
        self.read_cache.remove(&path);
        Ok(data.len())
    }

    /// Preallocate / zero-extend a regular file (`FUSE_FALLOCATE`).
    ///
    /// Supports standard zero-extension (`mode == 0`) and `FALLOC_FL_KEEP_SIZE` (`0x01`,
    /// preserving apparent file size). Rejects unknown mode flags with [`VfsError::Unsupported`],
    /// directories with [`VfsError::IsDirectory`], symlinks and ranges exceeding
    /// [`MAX_VFS_FILE_BYTES`] with [`VfsError::InvalidArgument`].
    pub fn fallocate(
        &mut self,
        repo: &Repository,
        ino: u64,
        mode: u32,
        offset: u64,
        length: u64,
    ) -> Result<(), VfsError> {
        if (mode & !FALLOC_FL_KEEP_SIZE) != 0 {
            return Err(VfsError::Unsupported(format!(
                "unsupported fallocate mode flags {mode:#x}"
            )));
        }
        let len_usize = usize::try_from(length)
            .ok()
            .filter(|&n| n <= MAX_VFS_FILE_BYTES)
            .ok_or_else(|| {
                VfsError::InvalidArgument(format!(
                    "fallocate length {length} exceeds VFS limit {MAX_VFS_FILE_BYTES}"
                ))
            })?;
        let (_off, end) = validate_vfs_write_range(offset, len_usize)?;

        if let Some(detached) = self.detached_nodes.get_mut(&ino) {
            let attr = detached.attr(ino);
            match attr.kind {
                VfsNodeKind::Directory => {
                    return Err(VfsError::IsDirectory(format!("inode {ino}")));
                }
                VfsNodeKind::Symlink => {
                    return Err(VfsError::InvalidArgument(format!(
                        "cannot fallocate symlink inode {ino}"
                    )));
                }
                VfsNodeKind::RegularFile => {}
            }
            if (mode & FALLOC_FL_KEEP_SIZE) == 0 && length > 0 && detached.bytes.len() < end {
                detached.bytes.resize(end, 0);
            }
            return Ok(());
        }

        let path = self.resolve_live_path(ino)?;
        let attr = self.getattr_path(repo, &path)?;
        match attr.kind {
            VfsNodeKind::Directory => return Err(VfsError::IsDirectory(path)),
            VfsNodeKind::Symlink => {
                return Err(VfsError::InvalidArgument(format!(
                    "cannot fallocate symlink `{path}`"
                )));
            }
            VfsNodeKind::RegularFile => {}
        }

        if (mode & FALLOC_FL_KEEP_SIZE) != 0 {
            return Ok(());
        }

        if length > 0 {
            let current_len = usize::try_from(attr.size).unwrap_or(MAX_VFS_FILE_BYTES);
            if current_len < end {
                let mut buf = self.read_full_path(repo, &path)?;
                if buf.len() < end {
                    buf.resize(end, 0);
                }
                let tree_mode = tree_mode_from_attr(&attr);
                self.ws.write_file(&path, buf, tree_mode)?;
            }
        }
        self.read_cache.remove(&path);
        Ok(())
    }

    /// Synchronize an inode's pending state (`FUSE_FSYNC`).
    ///
    /// Verifies that `ino` refers to a valid live or detached inode.
    pub fn fsync(&self, repo: &Repository, ino: u64, _datasync: bool) -> Result<(), VfsError> {
        let _ = self.resolve_node_kind_and_mode(repo, ino)?;
        Ok(())
    }

    /// Read a read-only virtual extended attribute for `ino` (`FUSE_GETXATTR`).
    ///
    /// Exposes `user.arks.workspace`, `user.arks.kind`, and `user.arks.base_commit`.
    /// Unknown attribute names return `Err(VfsError::NotFound("xattr:..."))` (mapped to
    /// `FUSE_ENODATA` on the FUSE wire).
    pub fn getxattr(&self, repo: &Repository, ino: u64, name: &str) -> Result<Vec<u8>, VfsError> {
        let (kind, _) = self.resolve_node_kind_and_mode(repo, ino)?;
        match name {
            "user.arks.workspace" => Ok(self.ws.workspace_id.as_bytes().to_vec()),
            "user.arks.kind" => Ok(match kind {
                VfsNodeKind::RegularFile => b"file".to_vec(),
                VfsNodeKind::Directory => b"dir".to_vec(),
                VfsNodeKind::Symlink => b"symlink".to_vec(),
            }),
            "user.arks.base_commit" => Ok(self.ws.base_commit_oid.as_bytes().to_vec()),
            _ => Err(VfsError::NotFound(format!("xattr:{name}"))),
        }
    }

    /// List read-only virtual extended attribute names for `ino` (`FUSE_LISTXATTR`).
    pub fn listxattr(&self, repo: &Repository, ino: u64) -> Result<Vec<String>, VfsError> {
        let _ = self.resolve_node_kind_and_mode(repo, ino)?;
        Ok(vec![
            "user.arks.workspace".to_string(),
            "user.arks.kind".to_string(),
            "user.arks.base_commit".to_string(),
        ])
    }

    /// Validate POSIX access permissions (`F_OK=0, X_OK=1, W_OK=2, R_OK=4`) for `ino` (`FUSE_ACCESS`).
    pub fn access(&self, repo: &Repository, ino: u64, mask: u32) -> Result<(), VfsError> {
        if mask > 7 {
            return Err(VfsError::InvalidArgument(format!(
                "invalid access mask {mask:#x}"
            )));
        }
        let (kind, mode) = self.resolve_node_kind_and_mode(repo, ino)?;
        if (mask & 1) != 0 && kind != VfsNodeKind::Directory && (mode & 0o111) == 0 {
            return Err(VfsError::PermissionDenied(format!(
                "inode {ino} lacks execute permission"
            )));
        }
        Ok(())
    }

    /// Reposition data/hole offset on a regular file (`FUSE_LSEEK`, `SEEK_DATA = 3`, `SEEK_HOLE = 4`).
    ///
    /// Returns `Err(VfsError::NotFound("ENXIO: ..."))` when `offset >= size` (mapped to
    /// `FUSE_ENXIO` on the FUSE wire).
    pub fn lseek(
        &mut self,
        repo: &Repository,
        ino: u64,
        offset: u64,
        whence: u32,
    ) -> Result<u64, VfsError> {
        if whence != SEEK_DATA && whence != SEEK_HOLE {
            return Err(VfsError::InvalidArgument(format!(
                "unsupported lseek whence {whence}"
            )));
        }
        let attr = self.getattr(repo, ino)?;
        if attr.kind == VfsNodeKind::Directory {
            return Err(VfsError::IsDirectory(format!("inode {ino}")));
        }
        if offset >= attr.size {
            return Err(VfsError::NotFound(format!(
                "ENXIO: offset {offset} past EOF {}",
                attr.size
            )));
        }
        match whence {
            SEEK_DATA => Ok(offset),
            SEEK_HOLE => Ok(attr.size),
            _ => Err(VfsError::InvalidArgument(format!(
                "unsupported lseek whence {whence}"
            ))),
        }
    }

    /// Create or overwrite a file by repository-relative path.
    pub fn write_path(
        &mut self,
        rel: &str,
        bytes: Vec<u8>,
        mode: TreeMode,
    ) -> Result<u64, VfsError> {
        if bytes.len() > MAX_VFS_FILE_BYTES {
            return Err(VfsError::InvalidArgument(format!(
                "requested file size {} exceeds VFS limit {MAX_VFS_FILE_BYTES}",
                bytes.len()
            )));
        }
        let norm = InMemoryWorkspace::normalize_path(rel)
            .map_err(|e| VfsError::InvalidArgument(e.to_string()))?;
        self.virtual_dirs.remove(&norm);
        self.deleted_dirs.remove(&norm);
        let mut cursor = norm.as_str();
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            self.deleted_dirs.remove(parent);
            self.virtual_dirs.insert(parent.to_string());
            cursor = parent;
        }
        self.ws.write_file(&norm, bytes, mode)?;
        self.read_cache.remove(&norm);
        Ok(self.intern_inode(&norm))
    }

    /// Unlink/delete a file by repository-relative path.
    pub fn unlink_path(&mut self, rel: &str) -> Result<(), VfsError> {
        let norm = InMemoryWorkspace::normalize_path(rel)
            .map_err(|e| VfsError::InvalidArgument(e.to_string()))?;
        if let Some(&ino) = self.path_to_ino.get(&norm)
            && self.has_open_handle(ino)
        {
            if let Some(OverlayEdit::Put { mode, bytes }) = self.ws.overlay.get(&norm) {
                let tree_mode = if mode == "100755" {
                    TreeMode::Executable
                } else if mode == "120000" {
                    TreeMode::Symlink
                } else {
                    TreeMode::File
                };
                self.detached_nodes.insert(
                    ino,
                    DetachedNode {
                        mode: tree_mode,
                        bytes: bytes.clone(),
                    },
                );
            } else if let Some(cached) = self.read_cache.peek(&norm) {
                self.detached_nodes.insert(
                    ino,
                    DetachedNode {
                        mode: TreeMode::File,
                        bytes: cached.to_vec(),
                    },
                );
            }
        }
        self.ws.delete_file(&norm)?;
        self.read_cache.remove(&norm);
        self.detach_path(&norm);
        Ok(())
    }

    /// Commit dirty VFS overlay directly into `arks-store` & `K-Journal` via structural sharing.
    pub fn commit(
        &mut self,
        repo: &mut Repository,
        kstore: &KineticStore,
        author: Signature,
        actor: &str,
        message: String,
        provenance: Option<ProvenanceHeader>,
    ) -> Result<(Oid, KineticEnvelope), VfsError> {
        let res = self
            .ws
            .commit_to_store(repo, kstore, author, actor, message, provenance)?;
        self.read_cache.clear();
        self.deleted_dirs.clear();
        self.virtual_dirs.clear();
        let oid_kind = oid_kind_of(repo);
        let new_root_tree = Oid::from_hex(&self.ws.base_tree_oid)?;
        let tracked_paths: Vec<String> = self
            .path_to_ino
            .keys()
            .filter(|p| !p.is_empty())
            .cloned()
            .collect();
        for path in tracked_paths {
            if lookup_tree_path(repo, oid_kind, new_root_tree, &path)?.is_none() {
                self.detach_path(&path);
            }
        }
        Ok(res)
    }

    fn resolve_node_kind_and_mode(
        &self,
        repo: &Repository,
        ino: u64,
    ) -> Result<(VfsNodeKind, u32), VfsError> {
        if let Some(detached) = self.detached_nodes.get(&ino) {
            let attr = detached.attr(ino);
            return Ok((attr.kind, attr.mode));
        }
        let path = self.resolve_live_path(ino)?;
        if path.is_empty() {
            return Ok((VfsNodeKind::Directory, 0o040_755));
        }
        if let Some(OverlayEdit::Put { mode, .. }) = self.ws.overlay.get(&path) {
            let (kind, posix_mode) = if mode == "100755" {
                (VfsNodeKind::RegularFile, 0o100_755)
            } else if mode == "120000" {
                (VfsNodeKind::Symlink, 0o120_777)
            } else {
                (VfsNodeKind::RegularFile, 0o100_644)
            };
            return Ok((kind, posix_mode));
        }
        if self.is_virtual_dir_path(&path) {
            return Ok((VfsNodeKind::Directory, 0o040_755));
        }
        if matches!(self.ws.overlay.get(&path), Some(OverlayEdit::Delete))
            || self.is_shadowed_by_deleted_or_file_ancestor(&path)
        {
            return Err(VfsError::NotFound(path));
        }
        let oid_kind = oid_kind_of(repo);
        let root_tree = Oid::from_hex(&self.ws.base_tree_oid)?;
        let Some((mode, _oid)) = lookup_tree_path(repo, oid_kind, root_tree, &path)? else {
            return Err(VfsError::NotFound(path));
        };
        if mode.is_tree() || mode == TreeMode::Gitlink {
            Ok((VfsNodeKind::Directory, 0o040_755))
        } else {
            let (kind, posix_mode) = match mode {
                TreeMode::Executable => (VfsNodeKind::RegularFile, 0o100_755),
                TreeMode::Symlink => (VfsNodeKind::Symlink, 0o120_777),
                _ => (VfsNodeKind::RegularFile, 0o100_644),
            };
            Ok((kind, posix_mode))
        }
    }

    fn collect_live_subtree(
        &mut self,
        repo: &Repository,
        dir_path: &str,
        rel_prefix: &str,
        files: &mut Vec<(String, TreeMode, Vec<u8>)>,
        subdirs: &mut Vec<String>,
    ) -> Result<(), VfsError> {
        let dir_ino = self.intern_inode(dir_path);
        let entries = self.readdir(repo, dir_ino)?;
        for entry in entries {
            let full_child = join_child_path(dir_path, &entry.name);
            let rel_child = join_child_path(rel_prefix, &entry.name);
            match entry.kind {
                VfsNodeKind::Directory => {
                    subdirs.push(rel_child.clone());
                    self.collect_live_subtree(repo, &full_child, &rel_child, files, subdirs)?;
                }
                VfsNodeKind::RegularFile | VfsNodeKind::Symlink => {
                    let attr = self.getattr_path(repo, &full_child)?;
                    let bytes = self.read_full_path(repo, &full_child)?;
                    let mode = tree_mode_from_attr(&attr);
                    files.push((rel_child, mode, bytes));
                }
            }
        }
        Ok(())
    }

    fn read_full_path(&mut self, repo: &Repository, norm: &str) -> Result<Vec<u8>, VfsError> {
        if norm.is_empty() {
            return Err(VfsError::IsDirectory(String::new()));
        }
        if let Some(OverlayEdit::Put { bytes, .. }) = self.ws.overlay.get(norm) {
            return Ok(bytes.clone());
        }
        if self.is_virtual_dir_path(norm) {
            return Err(VfsError::IsDirectory(norm.to_string()));
        }
        if matches!(self.ws.overlay.get(norm), Some(OverlayEdit::Delete))
            || self.is_shadowed_by_deleted_or_file_ancestor(norm)
        {
            return Err(VfsError::NotFound(norm.to_string()));
        }
        if let Some(cached) = self.read_cache.get_and_touch(norm) {
            return Ok(cached.to_vec());
        }
        let oid_kind = oid_kind_of(repo);
        let root_tree = Oid::from_hex(&self.ws.base_tree_oid)?;
        let Some((mode, oid)) = lookup_tree_path(repo, oid_kind, root_tree, norm)? else {
            return Err(VfsError::NotFound(norm.to_string()));
        };
        if mode.is_tree() || mode == TreeMode::Gitlink {
            return Err(VfsError::IsDirectory(norm.to_string()));
        }
        self.fetch_and_cache_blob(repo, norm, &oid)
    }

    fn load_blob_cached(
        &mut self,
        repo: &Repository,
        norm: &str,
        oid: &Oid,
    ) -> Result<Vec<u8>, VfsError> {
        if let Some(cached) = self.read_cache.get_and_touch(norm) {
            return Ok(cached.to_vec());
        }
        self.fetch_and_cache_blob(repo, norm, oid)
    }

    fn fetch_and_cache_blob(
        &mut self,
        repo: &Repository,
        norm: &str,
        oid: &Oid,
    ) -> Result<Vec<u8>, VfsError> {
        self.read_cache.record_miss();
        match repo.get_object(oid) {
            Ok(raw) => {
                let bytes = raw.payload;
                self.lazy_fetches += 1;
                self.read_cache.insert(norm.to_string(), bytes.clone());
                Ok(bytes)
            }
            Err(RepoError::Store(StoreError::NotFound(_))) if self.blob_hydrator.is_some() => {
                let Some(hydrator) = self.blob_hydrator.as_ref() else {
                    return Err(VfsError::NotFound(norm.to_string()));
                };
                let bytes = hydrator.hydrate_blob(oid, norm)?;
                if bytes.len() > MAX_VFS_FILE_BYTES {
                    return Err(VfsError::InvalidArgument(format!(
                        "hydrated blob `{norm}` size {} exceeds VFS limit {MAX_VFS_FILE_BYTES}",
                        bytes.len()
                    )));
                }
                let digest =
                    arks_hash::hash_object(repo.object_format(), "blob", &bytes).map_err(|e| {
                        VfsError::Protocol(format!(
                            "hydrated blob hash verification failed for `{norm}`: {e}"
                        ))
                    })?;
                let computed_oid = Oid::from_bytes(oid_kind_of(repo), digest.as_bytes())?;
                if computed_oid != *oid {
                    return Err(VfsError::Protocol(format!(
                        "hydrated blob OID mismatch for `{norm}`: expected {}, got {}",
                        oid.to_hex(),
                        computed_oid.to_hex()
                    )));
                }
                self.lazy_hydrations += 1;
                self.read_cache.insert(norm.to_string(), bytes.clone());
                Ok(bytes)
            }
            Err(err) => Err(VfsError::Repo(err)),
        }
    }
}

fn validate_vfs_file_size(new_size: u64) -> Result<usize, VfsError> {
    usize::try_from(new_size)
        .ok()
        .filter(|&n| n <= MAX_VFS_FILE_BYTES)
        .ok_or_else(|| {
            VfsError::InvalidArgument(format!(
                "requested file size {new_size} exceeds VFS limit {MAX_VFS_FILE_BYTES}"
            ))
        })
}

fn validate_vfs_write_range(offset: u64, data_len: usize) -> Result<(usize, usize), VfsError> {
    let off = usize::try_from(offset)
        .ok()
        .filter(|&n| n <= MAX_VFS_FILE_BYTES)
        .ok_or_else(|| {
            VfsError::InvalidArgument(format!(
                "write offset {offset} exceeds VFS limit {MAX_VFS_FILE_BYTES}"
            ))
        })?;
    let end = off
        .checked_add(data_len)
        .filter(|&n| n <= MAX_VFS_FILE_BYTES)
        .ok_or_else(|| {
            VfsError::InvalidArgument(format!(
                "write range {offset}..+{data_len} exceeds VFS limit {MAX_VFS_FILE_BYTES}"
            ))
        })?;
    Ok((off, end))
}

fn slice_read_bytes(data: &[u8], offset: u64, size: usize) -> Vec<u8> {
    let Ok(off) = usize::try_from(offset) else {
        return Vec::new();
    };
    if off >= data.len() {
        return Vec::new();
    }
    let end = off.saturating_add(size).min(data.len());
    data[off..end].to_vec()
}

fn tree_mode_from_attr(attr: &VfsNodeAttr) -> TreeMode {
    if attr.kind == VfsNodeKind::Symlink {
        TreeMode::Symlink
    } else if attr.mode & 0o111 != 0 {
        TreeMode::Executable
    } else {
        TreeMode::File
    }
}

fn validate_entry_name(name: &str) -> Result<(), VfsError> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name == "."
        || name == ".."
        || name == ".git"
    {
        return Err(VfsError::InvalidArgument(format!("invalid entry `{name}`")));
    }
    Ok(())
}

fn join_child_path(parent_path: &str, name: &str) -> String {
    if parent_path.is_empty() {
        name.to_string()
    } else {
        format!("{parent_path}/{name}")
    }
}

fn oid_kind_of(repo: &Repository) -> OidKind {
    match repo.object_format() {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_kinetic::{ChangeUid, KineticCommitSpec, Visibility};
    use arks_object::{RawObject, TreeEntry};
    use arks_store::ObjectStore;
    use std::fs;
    use std::sync::Mutex;
    use tempfile::TempDir;

    fn test_sig() -> Signature {
        Signature {
            name: "Projection Tester".into(),
            email: "proj@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        }
    }

    fn init_repo_with_blobs(blobs: &[(&str, TreeMode, &[u8])]) -> (TempDir, Repository, Oid) {
        let dir = TempDir::new().unwrap();
        let git_dir = dir.path().join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let mut repo = Repository::open(&git_dir).unwrap();
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let mut entries = Vec::new();
        for &(name, mode, payload) in blobs {
            let oid = repo
                .store_mut()
                .put(
                    ObjectFormat::Sha1,
                    &RawObject::new(ObjectKind::Blob, payload),
                )
                .unwrap();
            entries.push(TreeEntry {
                mode,
                name: name.to_string(),
                oid,
            });
        }
        let root_tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(entries).unwrap().encode().unwrap(),
                ),
            )
            .unwrap();
        let (c0, _) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: root_tree,
                    parents: vec![],
                    author: test_sig(),
                    committer: test_sig(),
                    message: "seed projection test\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Public,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &c0, None)
            .unwrap();
        (dir, repo, c0)
    }

    #[derive(Debug)]
    struct MapHydrator {
        blobs: HashMap<Oid, Vec<u8>>,
        calls: Mutex<Vec<(Oid, String)>>,
    }

    impl BlobHydrator for MapHydrator {
        fn hydrate_blob(&self, oid: &Oid, rel_path: &str) -> Result<Vec<u8>, VfsError> {
            self.calls
                .lock()
                .unwrap()
                .push((*oid, rel_path.to_string()));
            self.blobs
                .get(oid)
                .cloned()
                .ok_or_else(|| VfsError::NotFound(format!("remote blob {}", oid.to_hex())))
        }
    }

    #[test]
    fn bounded_lru_evicts_least_recently_used_and_respects_cap() {
        let (_dir, repo, c0) = init_repo_with_blobs(&[
            ("a.bin", TreeMode::File, &[b'a'; 10]),
            ("b.bin", TreeMode::File, &[b'b'; 10]),
            ("c.bin", TreeMode::File, &[b'c'; 10]),
            ("huge.bin", TreeMode::File, &[b'h'; 25]),
        ]);
        let mut vfs = VirtualTreeFs::open(&repo, "lru-ws", c0)
            .unwrap()
            .with_read_cache_max_bytes(20);
        assert_eq!(vfs.read_cache_max_bytes(), 20);
        assert_eq!(vfs.read_cache_bytes(), 0);
        assert_eq!(vfs.read_cache_len(), 0);

        let a = vfs.lookup(&repo, ROOT_INODE, "a.bin").unwrap();
        let b = vfs.lookup(&repo, ROOT_INODE, "b.bin").unwrap();
        assert_eq!(vfs.read_cache_bytes(), 20);
        assert_eq!(vfs.read_cache_len(), 2);
        assert_eq!(vfs.read_cache_misses(), 2);
        assert_eq!(vfs.read_cache_evictions(), 0);

        // Touch `a.bin` so `b.bin` becomes the LRU entry.
        assert_eq!(vfs.read(&repo, a.ino, 0, 10).unwrap(), vec![b'a'; 10]);
        assert_eq!(vfs.read_cache_hits(), 1);

        // Loading `c.bin` (10B) must evict `b.bin` and keep `a.bin` + `c.bin`.
        let c = vfs.lookup(&repo, ROOT_INODE, "c.bin").unwrap();
        assert_eq!(vfs.read_cache_bytes(), 20);
        assert_eq!(vfs.read_cache_len(), 2);
        assert_eq!(vfs.read_cache_evictions(), 1);

        // `a.bin` and `c.bin` hit cache; `b.bin` misses and re-evicts `a.bin`.
        let hits_before = vfs.read_cache_hits();
        assert_eq!(vfs.read(&repo, a.ino, 0, 10).unwrap(), vec![b'a'; 10]);
        assert_eq!(vfs.read(&repo, c.ino, 0, 10).unwrap(), vec![b'c'; 10]);
        assert_eq!(vfs.read_cache_hits(), hits_before + 2);

        let misses_before = vfs.read_cache_misses();
        assert_eq!(vfs.read(&repo, b.ino, 0, 10).unwrap(), vec![b'b'; 10]);
        assert_eq!(vfs.read_cache_misses(), misses_before + 1);
        assert!(vfs.read_cache_bytes() <= 20);

        // Oversized entry (> max_bytes) is served cleanly without exceeding cap.
        let huge = vfs.lookup(&repo, ROOT_INODE, "huge.bin").unwrap();
        assert_eq!(vfs.read(&repo, huge.ino, 0, 25).unwrap(), vec![b'h'; 25]);
        assert!(vfs.read_cache_bytes() <= 20);

        // Dynamic shrinking evicts down to new cap (including cap == 0).
        vfs.set_read_cache_max_bytes(10);
        assert!(vfs.read_cache_bytes() <= 10);
        assert_eq!(vfs.read_cache_len(), 1);

        vfs.set_read_cache_max_bytes(0);
        assert_eq!(vfs.read_cache_bytes(), 0);
        assert_eq!(vfs.read_cache_len(), 0);
        assert_eq!(vfs.read(&repo, a.ino, 0, 4).unwrap(), vec![b'a'; 4]);
        assert_eq!(vfs.read_cache_bytes(), 0);
    }

    #[test]
    fn lazy_blob_hydrator_verifies_oid_and_fails_closed_on_corruption() {
        let dir = TempDir::new().unwrap();
        let git_dir = dir.path().join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let mut repo = Repository::open(&git_dir).unwrap();
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let good_payload = b"hydrated promisor payload\n".to_vec();
        let good_digest =
            arks_hash::hash_object(ObjectFormat::Sha1, "blob", &good_payload).unwrap();
        let good_oid = Oid::from_bytes(OidKind::Sha1, good_digest.as_bytes()).unwrap();

        let bad_expected_payload = b"expected original payload\n";
        let bad_digest =
            arks_hash::hash_object(ObjectFormat::Sha1, "blob", bad_expected_payload).unwrap();
        let bad_oid = Oid::from_bytes(OidKind::Sha1, bad_digest.as_bytes()).unwrap();

        // Store ONLY the tree and commit; omit both blobs from `.git/objects` (promisor clone).
        let root_tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![
                        TreeEntry {
                            mode: TreeMode::File,
                            name: "corrupt.txt".into(),
                            oid: bad_oid,
                        },
                        TreeEntry {
                            mode: TreeMode::File,
                            name: "promisor.txt".into(),
                            oid: good_oid,
                        },
                    ])
                    .unwrap()
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        let (c0, _) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: root_tree,
                    parents: vec![],
                    author: test_sig(),
                    committer: test_sig(),
                    message: "seed promisor tree\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Public,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();

        let mut remote_map = HashMap::new();
        remote_map.insert(good_oid, good_payload.clone());
        remote_map.insert(bad_oid, b"tampered corrupt bytes!\n".to_vec());
        let hydrator = Arc::new(MapHydrator {
            blobs: remote_map,
            calls: Mutex::new(Vec::new()),
        });

        let mut vfs = VirtualTreeFs::open(&repo, "promisor-ws", c0)
            .unwrap()
            .with_blob_hydrator(Arc::clone(&hydrator) as Arc<dyn BlobHydrator>);
        assert_eq!(vfs.lazy_hydrations, 0);

        // Valid promisor blob hydrates, verifies OID, caches in LRU.
        let attr = vfs.lookup(&repo, ROOT_INODE, "promisor.txt").unwrap();
        assert_eq!(attr.size, good_payload.len() as u64);
        assert_eq!(vfs.lazy_hydrations, 1);
        assert_eq!(vfs.read(&repo, attr.ino, 0, 128).unwrap(), good_payload);
        // Second read hits LRU cache (no extra hydration).
        assert_eq!(vfs.lazy_hydrations, 1);
        assert_eq!(hydrator.calls.lock().unwrap().len(), 1);

        // Corrupt promisor blob MUST fail closed with VfsError::Protocol!
        let err = vfs
            .lookup(&repo, ROOT_INODE, "corrupt.txt")
            .expect_err("corrupt hydrated blob must fail OID check");
        assert!(
            matches!(err, VfsError::Protocol(_)),
            "expected Protocol error on OID mismatch, got {err:?}"
        );
        assert_eq!(vfs.lazy_hydrations, 1);
    }

    #[test]
    fn extended_posix_ops_fallocate_fsync_xattr_access_lseek() {
        let (_dir, repo, c0) = init_repo_with_blobs(&[
            ("data.txt", TreeMode::File, b"hello"),
            ("run.sh", TreeMode::Executable, b"#!/bin/sh\n"),
            ("link", TreeMode::Symlink, b"data.txt"),
        ]);
        let mut vfs = VirtualTreeFs::open(&repo, "ops-ws", c0).unwrap();
        assert_eq!(vfs.read_cache_max_bytes(), DEFAULT_READ_CACHE_MAX_BYTES);

        let data = vfs.lookup(&repo, ROOT_INODE, "data.txt").unwrap();
        let exec = vfs.lookup(&repo, ROOT_INODE, "run.sh").unwrap();
        let sym = vfs.lookup(&repo, ROOT_INODE, "link").unwrap();

        // fsync succeeds on live nodes and fails on unknown inode.
        vfs.fsync(&repo, ROOT_INODE, false).unwrap();
        vfs.fsync(&repo, data.ino, true).unwrap();
        assert!(matches!(
            vfs.fsync(&repo, 99_999, false),
            Err(VfsError::NotFound(_))
        ));

        // listxattr + getxattr expose virtual workspace metadata.
        let xnames = vfs.listxattr(&repo, data.ino).unwrap();
        assert_eq!(
            xnames,
            vec![
                "user.arks.workspace",
                "user.arks.kind",
                "user.arks.base_commit"
            ]
        );
        assert_eq!(
            vfs.getxattr(&repo, data.ino, "user.arks.workspace")
                .unwrap(),
            b"ops-ws"
        );
        assert_eq!(
            vfs.getxattr(&repo, data.ino, "user.arks.kind").unwrap(),
            b"file"
        );
        assert_eq!(
            vfs.getxattr(&repo, ROOT_INODE, "user.arks.kind").unwrap(),
            b"dir"
        );
        assert_eq!(
            vfs.getxattr(&repo, sym.ino, "user.arks.kind").unwrap(),
            b"symlink"
        );
        assert_eq!(
            vfs.getxattr(&repo, data.ino, "user.arks.base_commit")
                .unwrap(),
            c0.to_hex().as_bytes()
        );
        assert!(matches!(
            vfs.getxattr(&repo, data.ino, "user.unknown"),
            Err(VfsError::NotFound(_))
        ));

        // access checks F_OK/R_OK/W_OK/X_OK and rejects invalid mask > 7.
        vfs.access(&repo, ROOT_INODE, 5).unwrap(); // R_OK | X_OK on dir
        vfs.access(&repo, exec.ino, 1).unwrap(); // X_OK on 0o755
        vfs.access(&repo, data.ino, 6).unwrap(); // R_OK | W_OK on 0o644
        assert!(matches!(
            vfs.access(&repo, data.ino, 1),
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(matches!(
            vfs.access(&repo, data.ino, 8),
            Err(VfsError::InvalidArgument(_))
        ));

        // lseek SEEK_DATA / SEEK_HOLE + ENXIO at/past EOF.
        assert_eq!(vfs.lseek(&repo, data.ino, 2, SEEK_DATA).unwrap(), 2);
        assert_eq!(vfs.lseek(&repo, data.ino, 2, SEEK_HOLE).unwrap(), 5);
        assert!(matches!(
            vfs.lseek(&repo, data.ino, 5, SEEK_DATA),
            Err(VfsError::NotFound(_))
        ));
        assert!(matches!(
            vfs.lseek(&repo, data.ino, 0, 99),
            Err(VfsError::InvalidArgument(_))
        ));
        assert!(matches!(
            vfs.lseek(&repo, ROOT_INODE, 0, SEEK_DATA),
            Err(VfsError::IsDirectory(_))
        ));

        // fallocate: KEEP_SIZE preserves size, mode=0 zero-extends & invalidates cache.
        vfs.fallocate(&repo, data.ino, FALLOC_FL_KEEP_SIZE, 0, 32)
            .unwrap();
        assert_eq!(vfs.getattr(&repo, data.ino).unwrap().size, 5);

        vfs.fallocate(&repo, data.ino, 0, 4, 6).unwrap();
        assert_eq!(vfs.getattr(&repo, data.ino).unwrap().size, 10);
        assert_eq!(
            vfs.read(&repo, data.ino, 0, 16).unwrap(),
            b"hello\0\0\0\0\0"
        );
        assert!(matches!(
            vfs.fallocate(&repo, data.ino, 0x02, 0, 4),
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            vfs.fallocate(&repo, ROOT_INODE, 0, 0, 4),
            Err(VfsError::IsDirectory(_))
        ));
        assert!(matches!(
            vfs.fallocate(&repo, data.ino, 0, MAX_VFS_FILE_BYTES as u64, 1),
            Err(VfsError::InvalidArgument(_))
        ));

        // Detached open inode supports fallocate + fsync + lseek after unlink.
        let fh = vfs.open_file(&repo, data.ino).unwrap();
        vfs.unlink(&repo, ROOT_INODE, "data.txt").unwrap();
        vfs.fallocate(&repo, data.ino, 0, 10, 4).unwrap();
        assert_eq!(vfs.getattr(&repo, data.ino).unwrap().size, 14);
        vfs.fsync(&repo, data.ino, false).unwrap();
        assert_eq!(vfs.lseek(&repo, data.ino, 10, SEEK_HOLE).unwrap(), 14);
        vfs.release_file(data.ino, fh).unwrap();
    }
}
