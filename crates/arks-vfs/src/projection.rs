//! Clean-room lazy on-demand Virtual Tree Projection (`VirtualTreeFs`) backed directly
//! by `arks-store` + `InMemoryWorkspace` copy-on-write overlay.
//!
//! Serves inode-indexed `lookup`, `getattr`, `readdir`, `read`, `write`, `unlink`, and
//! `commit` without checking out untouched files to disk.

use crate::error::VfsError;
use arks_hash::ObjectFormat;
use arks_kinetic::{
    InMemoryWorkspace, KineticEnvelope, KineticStore, OverlayEdit, ProvenanceHeader,
    lookup_tree_path,
};
use arks_object::{ObjectKind, Signature, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Root inode number per POSIX / FUSE convention.
pub const ROOT_INODE: u64 = 1;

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

/// Lazy read-through Virtual Filesystem projection over a Git commit + CoW overlay.
#[derive(Debug)]
pub struct VirtualTreeFs {
    ws: InMemoryWorkspace,
    next_ino: u64,
    path_to_ino: HashMap<String, u64>,
    ino_to_path: HashMap<u64, String>,
    /// Read-through blob cache for frequently accessed files (bounded lazily).
    read_cache: HashMap<String, Vec<u8>>,
    /// Counter of lazy object reads performed from `arks-store`.
    pub lazy_fetches: usize,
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
        path_to_ino.insert(String::new(), ROOT_INODE);
        ino_to_path.insert(ROOT_INODE, String::new());
        Ok(Self {
            ws,
            next_ino: ROOT_INODE + 1,
            path_to_ino,
            ino_to_path,
            read_cache: HashMap::new(),
            lazy_fetches: 0,
        })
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

    pub fn path_for_inode(&self, ino: u64) -> Option<&str> {
        self.ino_to_path.get(&ino).map(String::as_str)
    }

    /// Resolve a child name under `parent_ino` and return its attributes.
    pub fn lookup(
        &mut self,
        repo: &Repository,
        parent_ino: u64,
        name: &str,
    ) -> Result<VfsNodeAttr, VfsError> {
        if name.is_empty() || name.contains('/') || name == ".." || name == "." {
            return Err(VfsError::InvalidArgument(format!("invalid entry `{name}`")));
        }
        let parent_path = self
            .ino_to_path
            .get(&parent_ino)
            .cloned()
            .ok_or_else(|| VfsError::NotFound(format!("inode {parent_ino}")))?;
        let child_path = if parent_path.is_empty() {
            name.to_string()
        } else {
            format!("{parent_path}/{name}")
        };
        let attr = self.getattr_path(repo, &child_path)?;
        Ok(attr)
    }

    /// Inspect metadata for an inode lazily.
    pub fn getattr(&mut self, repo: &Repository, ino: u64) -> Result<VfsNodeAttr, VfsError> {
        let path = self
            .ino_to_path
            .get(&ino)
            .cloned()
            .ok_or_else(|| VfsError::NotFound(format!("inode {ino}")))?;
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
        let norm = InMemoryWorkspace::normalize_path(rel)?;
        if let Some(edit) = self.ws.overlay.get(&norm).cloned() {
            return match edit {
                OverlayEdit::Delete => Err(VfsError::NotFound(norm)),
                OverlayEdit::Put { mode, bytes } => {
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
                    Ok(VfsNodeAttr {
                        ino,
                        kind,
                        size: bytes.len() as u64,
                        mode: posix_mode,
                    })
                }
            };
        }

        // Check if any non-deleted overlay path lives beneath `norm/` (virtual newly created dir).
        let dir_prefix = format!("{norm}/");
        if self
            .ws
            .overlay
            .iter()
            .any(|(p, e)| p.starts_with(&dir_prefix) && !matches!(e, OverlayEdit::Delete))
        {
            let ino = self.intern_inode(&norm);
            return Ok(VfsNodeAttr {
                ino,
                kind: VfsNodeKind::Directory,
                size: 0,
                mode: 0o040_755,
            });
        }

        let oid_kind = oid_kind_of(repo);
        let root_tree = Oid::from_hex(&self.ws.base_tree_oid)?;
        let Some((mode, oid)) = lookup_tree_path(repo, oid_kind, root_tree, &norm)? else {
            return Err(VfsError::NotFound(norm));
        };
        let ino = self.intern_inode(&norm);
        if mode.is_tree() {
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

    /// List entries of a directory inode lazily (merging base Git tree + RAM overlay).
    pub fn readdir(&mut self, repo: &Repository, dir_ino: u64) -> Result<Vec<VfsEntry>, VfsError> {
        let dir_path = self
            .ino_to_path
            .get(&dir_ino)
            .cloned()
            .ok_or_else(|| VfsError::NotFound(format!("inode {dir_ino}")))?;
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
                    let kind = if e.mode.is_tree() {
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

        let mut out = Vec::with_capacity(merged.len());
        for (name, kind) in merged {
            let child_path = if dir_path.is_empty() {
                name.clone()
            } else {
                format!("{dir_path}/{name}")
            };
            let ino = self.intern_inode(&child_path);
            out.push(VfsEntry { ino, name, kind });
        }
        Ok(out)
    }

    /// Lazy slice read of `size` bytes starting at `offset` from inode `ino`.
    pub fn read(
        &mut self,
        repo: &Repository,
        ino: u64,
        offset: u64,
        size: usize,
    ) -> Result<Vec<u8>, VfsError> {
        let path = self
            .ino_to_path
            .get(&ino)
            .cloned()
            .ok_or_else(|| VfsError::NotFound(format!("inode {ino}")))?;
        let data = self.read_full_path(repo, &path)?;
        let off = offset as usize;
        if off >= data.len() {
            return Ok(Vec::new());
        }
        let end = off.saturating_add(size).min(data.len());
        Ok(data[off..end].to_vec())
    }

    /// Copy-on-write slice write at `offset` into inode `ino` (strictly in RAM overlay).
    pub fn write(
        &mut self,
        repo: &Repository,
        ino: u64,
        offset: u64,
        data: &[u8],
    ) -> Result<usize, VfsError> {
        let path = self
            .ino_to_path
            .get(&ino)
            .cloned()
            .ok_or_else(|| VfsError::NotFound(format!("inode {ino}")))?;
        let mut buf = self.read_full_path(repo, &path).unwrap_or_default();
        let off = offset as usize;
        let end = off.saturating_add(data.len());
        if buf.len() < end {
            buf.resize(end, 0);
        }
        buf[off..end].copy_from_slice(data);
        self.ws.write_file(&path, buf, TreeMode::File)?;
        self.read_cache.remove(&path);
        Ok(data.len())
    }

    /// Create or overwrite a file by repository-relative path.
    pub fn write_path(
        &mut self,
        rel: &str,
        bytes: Vec<u8>,
        mode: TreeMode,
    ) -> Result<u64, VfsError> {
        let norm = InMemoryWorkspace::normalize_path(rel)?;
        self.ws.write_file(&norm, bytes, mode)?;
        self.read_cache.remove(&norm);
        Ok(self.intern_inode(&norm))
    }

    /// Unlink/delete a file by repository-relative path.
    pub fn unlink_path(&mut self, rel: &str) -> Result<(), VfsError> {
        let norm = InMemoryWorkspace::normalize_path(rel)?;
        self.ws.delete_file(&norm)?;
        self.read_cache.remove(&norm);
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
        Ok(res)
    }

    fn read_full_path(&mut self, repo: &Repository, norm: &str) -> Result<Vec<u8>, VfsError> {
        if let Some(edit) = self.ws.overlay.get(norm) {
            return match edit {
                OverlayEdit::Put { bytes, .. } => Ok(bytes.clone()),
                OverlayEdit::Delete => Err(VfsError::NotFound(norm.to_string())),
            };
        }
        if let Some(cached) = self.read_cache.get(norm) {
            return Ok(cached.clone());
        }
        let oid_kind = oid_kind_of(repo);
        let root_tree = Oid::from_hex(&self.ws.base_tree_oid)?;
        let Some((mode, oid)) = lookup_tree_path(repo, oid_kind, root_tree, norm)? else {
            return Err(VfsError::NotFound(norm.to_string()));
        };
        if mode.is_tree() {
            return Err(VfsError::InvalidArgument(format!(
                "`{norm}` is a directory"
            )));
        }
        self.load_blob_cached(repo, norm, &oid)
    }

    fn load_blob_cached(
        &mut self,
        repo: &Repository,
        norm: &str,
        oid: &Oid,
    ) -> Result<Vec<u8>, VfsError> {
        if let Some(cached) = self.read_cache.get(norm) {
            return Ok(cached.clone());
        }
        let bytes = repo.get_object(oid)?.payload;
        self.lazy_fetches += 1;
        if self.read_cache.len() < 4096 {
            self.read_cache.insert(norm.to_string(), bytes.clone());
        }
        Ok(bytes)
    }
}

fn oid_kind_of(repo: &Repository) -> OidKind {
    match repo.object_format() {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    }
}
