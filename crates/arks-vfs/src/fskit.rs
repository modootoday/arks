//! Clean-room macOS 15.4+ `FSKit` volume adapter boundary (`arks v2.0`, Gate G64).
//!
//! Models Apple's `FSKit` volume operations (`FSVolumeOperations` / `FSItemAttributes` /
//! `FSDirectoryEntryPacker`) directly over [`VirtualTreeFs`] with zero `unsafe`.
//!
//! Signed macOS 15.4+ `FSKit` `.appex` extensions require Apple Team-ID provisioning and
//! remain honestly host-gated (`fskit_signed_extension_available: false`) in unsigned CLI
//! builds and containers; unsigned macOS hosts should use [`crate::nfs_v3`] loopback mounts.

use crate::error::VfsError;
use crate::projection::{ROOT_INODE, VfsNodeAttr, VfsNodeKind, VfsStatFs, VirtualTreeFs};
use arks_repo::Repository;
use serde::{Deserialize, Serialize};

/// Host capability report for macOS 15.4+ `FSKit` signed extensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsKitCapability {
    pub macos_host: bool,
    pub fskit_signed_extension_available: bool,
    pub detail: String,
}

/// Probe macOS 15.4+ `FSKit` extension readiness honestly.
///
/// Always reports `fskit_signed_extension_available: false` in unsigned CLI builds and
/// containers because activating an `FSKit` `.appex` requires Apple Team-ID code signing.
pub fn probe_fskit_capability() -> FsKitCapability {
    #[cfg(target_os = "macos")]
    {
        FsKitCapability {
            macos_host: true,
            fskit_signed_extension_available: false,
            detail: "host-gated: signed macOS 15.4+ FSKit extension requires Apple Team ID provisioning; use zero-install loopback NFSv3 for unsigned mounts"
                .to_string(),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        FsKitCapability {
            macos_host: false,
            fskit_signed_extension_available: false,
            detail: "unsupported: macOS 15.4+ FSKit is only available on macOS hosts".to_string(),
        }
    }
}

/// FSKit item type (`FSItemType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FsKitItemType {
    File,
    Directory,
    Symlink,
}

impl From<VfsNodeKind> for FsKitItemType {
    fn from(kind: VfsNodeKind) -> Self {
        match kind {
            VfsNodeKind::RegularFile => Self::File,
            VfsNodeKind::Directory => Self::Directory,
            VfsNodeKind::Symlink => Self::Symlink,
        }
    }
}

/// Typed `FSKit` item metadata (`FSItemAttributes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsKitItemAttributes {
    pub item_id: u64,
    pub item_type: FsKitItemType,
    pub size: u64,
    pub alloc_size: u64,
    pub mode: u32,
    pub link_count: u32,
    pub uid: u32,
    pub gid: u32,
}

impl From<VfsNodeAttr> for FsKitItemAttributes {
    fn from(attr: VfsNodeAttr) -> Self {
        let link_count = if attr.kind == VfsNodeKind::Directory {
            2
        } else {
            1
        };
        Self {
            item_id: attr.ino,
            item_type: FsKitItemType::from(attr.kind),
            size: attr.size,
            alloc_size: attr.size.div_ceil(4096).saturating_mul(4096),
            mode: attr.mode,
            link_count,
            uid: 0,
            gid: 0,
        }
    }
}

/// Partial attribute update request (`FSItemSetAttributesRequest`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsKitSetAttributesRequest {
    pub size: Option<u64>,
    pub mode: Option<u32>,
}

/// Directory entry packed for `FSVolumeOperations::enumerateDirectory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsKitDirEntry {
    pub item_id: u64,
    pub name: String,
    pub item_type: FsKitItemType,
    pub next_cookie: u64,
}

/// Typed `FSKit` volume adapter wrapping [`VirtualTreeFs`].
#[derive(Debug)]
pub struct FsKitVolumeAdapter {
    fs: VirtualTreeFs,
}

impl FsKitVolumeAdapter {
    /// Wrap an open [`VirtualTreeFs`] projection as an `FSKit` volume adapter.
    pub fn new(fs: VirtualTreeFs) -> Self {
        Self { fs }
    }

    /// Root item identifier (`FSItemIdentifierRootDirectory`, mapped to `ROOT_INODE`).
    pub fn root_item_id(&self) -> u64 {
        ROOT_INODE
    }

    /// Shared reference to the underlying [`VirtualTreeFs`].
    pub fn inner(&self) -> &VirtualTreeFs {
        &self.fs
    }

    /// Mutable reference to the underlying [`VirtualTreeFs`].
    pub fn inner_mut(&mut self) -> &mut VirtualTreeFs {
        &mut self.fs
    }

    /// Consume the adapter and return the underlying [`VirtualTreeFs`].
    pub fn into_inner(self) -> VirtualTreeFs {
        self.fs
    }

    /// Resolve `name` inside directory `dir_id` (`lookupItemNamed:inDirectory:`).
    pub fn lookup_item(
        &mut self,
        repo: &Repository,
        dir_id: u64,
        name: &str,
    ) -> Result<FsKitItemAttributes, VfsError> {
        let attr = self.fs.lookup(repo, dir_id, name)?;
        Ok(FsKitItemAttributes::from(attr))
    }

    /// Fetch attributes for `item_id` (`getAttributes:ofItem:`).
    pub fn get_attributes(
        &mut self,
        repo: &Repository,
        item_id: u64,
    ) -> Result<FsKitItemAttributes, VfsError> {
        let attr = self.fs.getattr(repo, item_id)?;
        Ok(FsKitItemAttributes::from(attr))
    }

    /// Mutate size and/or POSIX mode on `item_id` (`setAttributes:onItem:`).
    pub fn set_attributes(
        &mut self,
        repo: &Repository,
        item_id: u64,
        req: &FsKitSetAttributesRequest,
    ) -> Result<FsKitItemAttributes, VfsError> {
        let attr = self.fs.setattr(repo, item_id, req.size, req.mode)?;
        Ok(FsKitItemAttributes::from(attr))
    }

    /// Enumerate directory entries starting at `cookie` (0-based cursor), returning
    /// `(entries, eof)` (`enumerateDirectory:startingAtCookie:verifier:attributes:packer:`).
    pub fn enumerate_directory(
        &mut self,
        repo: &Repository,
        dir_id: u64,
        cookie: u64,
        max_entries: usize,
    ) -> Result<(Vec<FsKitDirEntry>, bool), VfsError> {
        let all = self.fs.readdir(repo, dir_id)?;
        let start = usize::try_from(cookie).unwrap_or(all.len());
        if start >= all.len() {
            return Ok((Vec::new(), true));
        }
        let limit = if max_entries == 0 {
            all.len() - start
        } else {
            max_entries
        };
        let end = start.saturating_add(limit).min(all.len());
        let mut out = Vec::with_capacity(end - start);
        for (offset, entry) in all[start..end].iter().enumerate() {
            out.push(FsKitDirEntry {
                item_id: entry.ino,
                name: entry.name.clone(),
                item_type: FsKitItemType::from(entry.kind),
                next_cookie: (start + offset + 1) as u64,
            });
        }
        let eof = end >= all.len();
        Ok((out, eof))
    }

    /// Read up to `length` bytes from `item_id` starting at `offset` (`readFromFile:offset:length:`).
    pub fn read_file(
        &mut self,
        repo: &Repository,
        item_id: u64,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, VfsError> {
        self.fs.read(repo, item_id, offset, length)
    }

    /// Write `data` into `item_id` starting at `offset` (`writeContents:toFile:atOffset:`).
    pub fn write_file(
        &mut self,
        repo: &Repository,
        item_id: u64,
        offset: u64,
        data: &[u8],
    ) -> Result<usize, VfsError> {
        self.fs.write(repo, item_id, offset, data)
    }

    /// Create a regular file, directory, or symlink inside `dir_id`
    /// (`createItemNamed:type:inDirectory:attributes:` / `createSymbolicLinkNamed:`).
    pub fn create_item(
        &mut self,
        repo: &Repository,
        dir_id: u64,
        name: &str,
        item_type: FsKitItemType,
        mode: u32,
        symlink_target: Option<&[u8]>,
    ) -> Result<FsKitItemAttributes, VfsError> {
        match item_type {
            FsKitItemType::File => {
                let (attr, fh) = self.fs.create(repo, dir_id, name, mode)?;
                let _ = self.fs.release_file(attr.ino, fh);
                Ok(FsKitItemAttributes::from(attr))
            }
            FsKitItemType::Directory => {
                let attr = self.fs.mkdir(repo, dir_id, name)?;
                Ok(FsKitItemAttributes::from(attr))
            }
            FsKitItemType::Symlink => {
                let target = symlink_target.ok_or_else(|| {
                    VfsError::InvalidArgument("symlink creation requires target bytes".into())
                })?;
                let attr = self.fs.symlink(repo, dir_id, name, target)?;
                Ok(FsKitItemAttributes::from(attr))
            }
        }
    }

    /// Remove a file, symlink, or empty directory named `name` inside `dir_id`
    /// (`removeItem:named:fromDirectory:`).
    pub fn remove_item(
        &mut self,
        repo: &Repository,
        dir_id: u64,
        name: &str,
    ) -> Result<(), VfsError> {
        let attr = self.fs.lookup(repo, dir_id, name)?;
        self.fs.forget(attr.ino, 1);
        if attr.kind == VfsNodeKind::Directory {
            self.fs.rmdir(repo, dir_id, name)
        } else {
            self.fs.unlink(repo, dir_id, name)
        }
    }

    /// Atomically rename an entry across directories (`renameItem:inDirectory:named:toDirectory:newName:`).
    pub fn rename_item(
        &mut self,
        repo: &Repository,
        src_dir_id: u64,
        src_name: &str,
        dst_dir_id: u64,
        dst_name: &str,
    ) -> Result<(), VfsError> {
        self.fs
            .rename(repo, src_dir_id, src_name, dst_dir_id, dst_name)
    }

    /// Read target path bytes of a symbolic link item (`readSymbolicLink:`).
    pub fn read_symbolic_link(
        &mut self,
        repo: &Repository,
        item_id: u64,
    ) -> Result<Vec<u8>, VfsError> {
        self.fs.readlink(repo, item_id)
    }

    /// Return volume capacity statistics (`volumeStatistics`).
    pub fn volume_statistics(&self) -> VfsStatFs {
        self.fs.statfs()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_hash::ObjectFormat;
    use arks_kinetic::{ChangeUid, KineticCommitSpec, KineticStore, Visibility};
    use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_oid::Oid;
    use arks_store::ObjectStore;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn test_sig() -> Signature {
        Signature {
            name: "FSKit Tester".into(),
            email: "fskit@example.com".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        }
    }

    fn init_repo(dir: &Path) -> (Repository, Oid) {
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let mut repo = Repository::open(&git_dir).unwrap();
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let b1 = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"alpha\n"),
            )
            .unwrap();
        let b2 = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"beta\n"),
            )
            .unwrap();
        let root_tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![
                        TreeEntry {
                            mode: TreeMode::File,
                            name: "a.txt".into(),
                            oid: b1,
                        },
                        TreeEntry {
                            mode: TreeMode::File,
                            name: "b.txt".into(),
                            oid: b2,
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
                    message: "seed fskit\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Public,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        (repo, c0)
    }

    #[test]
    fn fskit_capability_reports_honest_host_gate() {
        let cap = probe_fskit_capability();
        assert!(!cap.fskit_signed_extension_available);
        assert_eq!(cap.macos_host, cfg!(target_os = "macos"));
        if cap.macos_host {
            assert!(cap.detail.contains("Apple Team ID"));
            assert!(cap.detail.contains("NFSv3"));
        } else {
            assert!(cap.detail.contains("only available on macOS"));
        }
    }

    #[test]
    fn fskit_volume_adapter_full_operations() {
        let tmp = TempDir::new().unwrap();
        let (repo, c0) = init_repo(tmp.path());
        let fs = VirtualTreeFs::open(&repo, "fskit-ws", c0).unwrap();
        let mut vol = FsKitVolumeAdapter::new(fs);
        let root = vol.root_item_id();
        assert_eq!(root, ROOT_INODE);

        // Lookup + get_attributes + read_file
        let a_attr = vol.lookup_item(&repo, root, "a.txt").unwrap();
        assert_eq!(a_attr.item_type, FsKitItemType::File);
        assert_eq!(a_attr.size, 6);
        assert_eq!(vol.get_attributes(&repo, a_attr.item_id).unwrap(), a_attr);
        assert_eq!(
            vol.read_file(&repo, a_attr.item_id, 0, 64).unwrap(),
            b"alpha\n"
        );

        // Create dir, file, and symlink
        let dir_attr = vol
            .create_item(&repo, root, "sub", FsKitItemType::Directory, 0o755, None)
            .unwrap();
        assert_eq!(dir_attr.item_type, FsKitItemType::Directory);

        let file_attr = vol
            .create_item(
                &repo,
                dir_attr.item_id,
                "new.txt",
                FsKitItemType::File,
                0o644,
                None,
            )
            .unwrap();
        assert_eq!(
            vol.write_file(&repo, file_attr.item_id, 0, b"fskit-data")
                .unwrap(),
            10
        );
        assert_eq!(
            vol.read_file(&repo, file_attr.item_id, 6, 4).unwrap(),
            b"data"
        );

        let updated = vol
            .set_attributes(
                &repo,
                file_attr.item_id,
                &FsKitSetAttributesRequest {
                    size: Some(5),
                    mode: Some(0o755),
                },
            )
            .unwrap();
        assert_eq!(updated.size, 5);
        assert_eq!(updated.mode, 0o100_755);
        assert_eq!(
            vol.read_file(&repo, file_attr.item_id, 0, 16).unwrap(),
            b"fskit"
        );

        let link_attr = vol
            .create_item(
                &repo,
                dir_attr.item_id,
                "lnk",
                FsKitItemType::Symlink,
                0o777,
                Some(b"../a.txt"),
            )
            .unwrap();
        assert_eq!(
            vol.read_symbolic_link(&repo, link_attr.item_id).unwrap(),
            b"../a.txt"
        );

        // Paginated directory enumeration
        let (page1, eof1) = vol.enumerate_directory(&repo, root, 0, 2).unwrap();
        assert_eq!(page1.len(), 2);
        assert!(!eof1);
        let (page2, eof2) = vol
            .enumerate_directory(&repo, root, page1[1].next_cookie, 2)
            .unwrap();
        assert_eq!(page2.len(), 1);
        assert!(eof2);

        // Rename + remove file, symlink, and directory
        vol.rename_item(&repo, dir_attr.item_id, "new.txt", root, "moved.txt")
            .unwrap();
        vol.remove_item(&repo, root, "moved.txt").unwrap();
        vol.remove_item(&repo, dir_attr.item_id, "lnk").unwrap();
        vol.remove_item(&repo, root, "sub").unwrap();
        assert!(matches!(
            vol.lookup_item(&repo, root, "sub"),
            Err(VfsError::NotFound(_))
        ));
        assert!(vol.volume_statistics().blocks > 0);
    }
}
