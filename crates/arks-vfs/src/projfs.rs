//! Clean-room Windows ProjFS (`ProjectedFSLib`) adapter boundary (`arks v2.0`, Gate G64).
//!
//! Maps Microsoft Windows Projected File System (`PRJ_CALLBACKS`: directory enumeration,
//! placeholder metadata, lazy file hydration, filename queries, and mutation notifications)
//! onto [`VirtualTreeFs`].
//!
//! Host-gate honesty: probing `ProjectedFSLib.dll` on Windows checks DLL/symbol presence
//! without claiming kernel driver readiness (`projfs_driver_available` remains `false`
//! unless explicitly validated against an active Windows ProjFS virtualization root).

use crate::error::VfsError;
use crate::projection::{ROOT_INODE, VfsNodeAttr, VfsNodeKind, VirtualTreeFs};
use arks_object::TreeMode;
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// Standard Win32 file attribute bitmask values used in `PRJ_FILE_BASIC_INFO`.
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

/// Host capability report for Windows Projected File System (`ProjectedFSLib`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjFsCapability {
    pub windows_host: bool,
    pub projfs_dll_present: bool,
    pub projfs_driver_available: bool,
    pub detail: String,
}

/// Probe host Windows ProjFS (`ProjectedFSLib.dll`) readiness honestly.
pub fn probe_projfs_capability() -> ProjFsCapability {
    #[cfg(target_os = "windows")]
    {
        let dll_present = probe_projectedfslib_dll();
        let detail = if dll_present {
            "host-gated: ProjectedFSLib.dll and PrjStartVirtualizing detected, but kernel ProjFS virtualization root requires active Windows Projected File System driver validation"
                .to_string()
        } else {
            "host-gated: ProjectedFSLib.dll not found or Windows Projected File System optional feature not enabled"
                .to_string()
        };
        ProjFsCapability {
            windows_host: true,
            projfs_dll_present: dll_present,
            projfs_driver_available: false,
            detail,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        ProjFsCapability {
            windows_host: false,
            projfs_dll_present: false,
            projfs_driver_available: false,
            detail:
                "unsupported: Windows ProjFS (ProjectedFSLib) is only available on Windows hosts"
                    .to_string(),
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn probe_projectedfslib_dll() -> bool {
    use std::ffi::c_void;

    // Restrict DLL resolution strictly to `%SystemRoot%\System32` (prevents CWE-427 CWD hijacking).
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(
            lp_lib_file_name: *const u16,
            h_file: *mut c_void,
            dw_flags: u32,
        ) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
    }

    let dll_name: Vec<u16> = "ProjectedFSLib.dll\0".encode_utf16().collect();
    // SAFETY: `dll_name` is a valid NUL-terminated UTF-16 string; `h_file` is reserved NULL;
    // `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts lookup strictly to System32.
    let module = unsafe {
        LoadLibraryExW(
            dll_name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return false;
    }
    let proc_name = b"PrjStartVirtualizing\0";
    // SAFETY: `module` is a valid non-null handle returned by `LoadLibraryExW` and `proc_name`
    // is a NUL-terminated ASCII symbol name.
    let proc_ptr = unsafe { GetProcAddress(module, proc_name.as_ptr()) };
    // SAFETY: `module` is a valid non-null handle returned by `LoadLibraryExW` and is freed
    // exactly once here.
    unsafe {
        let _ = FreeLibrary(module);
    }
    !proc_ptr.is_null()
}

/// Basic placeholder metadata mirroring Win32 `PRJ_FILE_BASIC_INFO`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjFsFileBasicInfo {
    pub is_directory: bool,
    pub file_size: i64,
    pub file_attributes: u32,
    pub ino: u64,
}

impl From<VfsNodeAttr> for ProjFsFileBasicInfo {
    fn from(attr: VfsNodeAttr) -> Self {
        let (is_directory, file_attributes) = match attr.kind {
            VfsNodeKind::Directory => (true, FILE_ATTRIBUTE_DIRECTORY),
            VfsNodeKind::RegularFile => (false, FILE_ATTRIBUTE_NORMAL),
            VfsNodeKind::Symlink => (false, FILE_ATTRIBUTE_REPARSE_POINT),
        };
        let file_size = i64::try_from(attr.size).unwrap_or(i64::MAX);
        Self {
            is_directory,
            file_size,
            file_attributes,
            ino: attr.ino,
        }
    }
}

/// Directory entry emitted by [`ProjFsAdapter::get_directory_enumeration`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjFsDirEntry {
    pub name: String,
    pub info: ProjFsFileBasicInfo,
}

/// Stateful ProjFS directory enumeration session keyed by `enumeration_id` (GUID as `u128`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjFsEnumerationSession {
    pub enumeration_id: u128,
    pub dir_path: String,
    pub entries: Vec<ProjFsDirEntry>,
    pub cursor: usize,
    pub search_expression: Option<String>,
}

/// ProjFS notification payloads mirrored from `PRJ_NOTIFICATION_CB`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjFsNotification {
    FileOpened {
        rel_path: String,
    },
    NewFileCreated {
        rel_path: String,
        is_directory: bool,
    },
    FileOverwritten {
        rel_path: String,
    },
    PreDelete {
        rel_path: String,
        is_directory: bool,
    },
    PreRename {
        old_rel_path: String,
        new_rel_path: String,
    },
    FileRenamed {
        old_rel_path: String,
        new_rel_path: String,
    },
    FileHandleClosedModified {
        rel_path: String,
        new_bytes: Vec<u8>,
    },
    FileHandleClosedDeleted {
        rel_path: String,
        is_directory: bool,
    },
}

/// Pure-Rust ProjFS callback adapter backed by [`VirtualTreeFs`].
#[derive(Debug)]
pub struct ProjFsAdapter {
    fs: VirtualTreeFs,
    enumerations: HashMap<u128, ProjFsEnumerationSession>,
    notifications: Vec<ProjFsNotification>,
}

impl ProjFsAdapter {
    /// Wrap an open [`VirtualTreeFs`] projection as a ProjFS callback provider.
    pub fn new(fs: VirtualTreeFs) -> Self {
        Self {
            fs,
            enumerations: HashMap::new(),
            notifications: Vec::new(),
        }
    }

    pub fn inner(&self) -> &VirtualTreeFs {
        &self.fs
    }

    pub fn inner_mut(&mut self) -> &mut VirtualTreeFs {
        &mut self.fs
    }

    pub fn into_inner(self) -> VirtualTreeFs {
        self.fs
    }

    pub fn active_enumeration_count(&self) -> usize {
        self.enumerations.len()
    }

    /// Drain recorded notifications handled by [`Self::handle_notification`].
    pub fn drain_notifications(&mut self) -> Vec<ProjFsNotification> {
        std::mem::take(&mut self.notifications)
    }

    /// `PRJ_START_DIRECTORY_ENUMERATION_CB`: snapshot and sort directory children for
    /// `enumeration_id` (case-insensitive ordering per `PrjFileNameCompare`).
    pub fn start_directory_enumeration(
        &mut self,
        repo: &Repository,
        enumeration_id: u128,
        rel_dir_path: &str,
    ) -> Result<(), VfsError> {
        let norm_dir = normalize_projfs_path(rel_dir_path)?;
        let dir_attr = self.fs.getattr_path(repo, &norm_dir)?;
        if dir_attr.kind != VfsNodeKind::Directory {
            return Err(VfsError::NotDirectory(norm_dir));
        }
        let raw_entries = self.fs.readdir(repo, dir_attr.ino)?;
        let mut entries = Vec::with_capacity(raw_entries.len());
        for entry in raw_entries {
            let attr = self.fs.getattr(repo, entry.ino)?;
            entries.push(ProjFsDirEntry {
                name: entry.name,
                info: ProjFsFileBasicInfo::from(attr),
            });
        }
        entries.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });

        self.enumerations.insert(
            enumeration_id,
            ProjFsEnumerationSession {
                enumeration_id,
                dir_path: norm_dir,
                entries,
                cursor: 0,
                search_expression: None,
            },
        );
        Ok(())
    }

    /// `PRJ_GET_DIRECTORY_ENUMERATION_CB`: yield up to `max_entries` entries matching the
    /// optional Windows wildcard `search_expression`, advancing the session cursor.
    pub fn get_directory_enumeration(
        &mut self,
        enumeration_id: u128,
        search_expression: Option<&str>,
        restart_scan: bool,
        max_entries: usize,
    ) -> Result<Vec<ProjFsDirEntry>, VfsError> {
        let session = self
            .enumerations
            .get_mut(&enumeration_id)
            .ok_or_else(|| VfsError::NotFound(format!("projfs enumeration {enumeration_id}")))?;

        if restart_scan {
            session.cursor = 0;
            if let Some(expr) = search_expression {
                session.search_expression = Some(expr.to_string());
            }
        } else if session.search_expression.is_none()
            && let Some(expr) = search_expression
        {
            session.search_expression = Some(expr.to_string());
        }

        let limit = if max_entries == 0 {
            usize::MAX
        } else {
            max_entries
        };
        let pattern = session.search_expression.as_deref();
        let mut out = Vec::new();

        while session.cursor < session.entries.len() && out.len() < limit {
            let entry = &session.entries[session.cursor];
            session.cursor += 1;
            let matches = match pattern {
                Some(pat) if !pat.is_empty() => wildcard_match_ci(pat, &entry.name),
                _ => true,
            };
            if matches {
                out.push(entry.clone());
            }
        }

        Ok(out)
    }

    /// `PRJ_END_DIRECTORY_ENUMERATION_CB`: tear down an active enumeration session.
    pub fn end_directory_enumeration(&mut self, enumeration_id: u128) -> Result<(), VfsError> {
        self.enumerations
            .remove(&enumeration_id)
            .map(|_| ())
            .ok_or_else(|| VfsError::NotFound(format!("projfs enumeration {enumeration_id}")))
    }

    /// `PRJ_GET_PLACEHOLDER_INFO_CB`: fetch placeholder file/directory metadata lazily.
    pub fn get_placeholder_info(
        &mut self,
        repo: &Repository,
        rel_path: &str,
    ) -> Result<ProjFsFileBasicInfo, VfsError> {
        let norm = normalize_projfs_path(rel_path)?;
        let attr = self.fs.getattr_path(repo, &norm)?;
        Ok(ProjFsFileBasicInfo::from(attr))
    }

    /// `PRJ_GET_FILE_DATA_CB`: stream file bytes on demand starting at `byte_offset`.
    pub fn get_file_data(
        &mut self,
        repo: &Repository,
        rel_path: &str,
        byte_offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, VfsError> {
        let norm = normalize_projfs_path(rel_path)?;
        let attr = self.fs.getattr_path(repo, &norm)?;
        if attr.kind == VfsNodeKind::Directory {
            return Err(VfsError::IsDirectory(norm));
        }
        self.fs.read(repo, attr.ino, byte_offset, length)
    }

    /// `PRJ_QUERY_FILE_NAME_CB`: report whether `rel_path` exists in the projected tree.
    pub fn query_file_name(&mut self, repo: &Repository, rel_path: &str) -> Result<bool, VfsError> {
        let norm = normalize_projfs_path(rel_path)?;
        match self.fs.getattr_path(repo, &norm) {
            Ok(_) => Ok(true),
            Err(VfsError::NotFound(_)) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// `PRJ_NOTIFICATION_CB`: process filesystem mutation notifications into [`VirtualTreeFs`].
    pub fn handle_notification(
        &mut self,
        repo: &Repository,
        notification: ProjFsNotification,
    ) -> Result<(), VfsError> {
        match &notification {
            ProjFsNotification::NewFileCreated {
                rel_path,
                is_directory,
            } => {
                let norm = normalize_projfs_path(rel_path)?;
                let (parent_ino, name) = self.resolve_parent_and_name(repo, &norm)?;
                if *is_directory {
                    let _ = self.fs.mkdir(repo, parent_ino, &name)?;
                } else {
                    let (attr, fh) = self.fs.create(repo, parent_ino, &name, 0o644)?;
                    let _ = self.fs.release_file(attr.ino, fh);
                }
            }
            ProjFsNotification::FileHandleClosedModified {
                rel_path,
                new_bytes,
            } => {
                let norm = normalize_projfs_path(rel_path)?;
                if norm.is_empty() {
                    return Err(VfsError::IsDirectory(norm));
                }
                let mode = match self.fs.getattr_path(repo, &norm) {
                    Ok(attr) if attr.mode & 0o111 != 0 => TreeMode::Executable,
                    _ => TreeMode::File,
                };
                let _ = self.fs.write_path(&norm, new_bytes.clone(), mode)?;
            }
            ProjFsNotification::FileHandleClosedDeleted {
                rel_path,
                is_directory,
            } => {
                let norm = normalize_projfs_path(rel_path)?;
                let (parent_ino, name) = self.resolve_parent_and_name(repo, &norm)?;
                if *is_directory {
                    self.fs.rmdir(repo, parent_ino, &name)?;
                } else {
                    self.fs.unlink(repo, parent_ino, &name)?;
                }
            }
            ProjFsNotification::FileRenamed {
                old_rel_path,
                new_rel_path,
            } => {
                let old_norm = normalize_projfs_path(old_rel_path)?;
                let new_norm = normalize_projfs_path(new_rel_path)?;
                let (old_parent_ino, old_name) = self.resolve_parent_and_name(repo, &old_norm)?;
                let (new_parent_ino, new_name) = self.resolve_parent_and_name(repo, &new_norm)?;
                self.fs
                    .rename(repo, old_parent_ino, &old_name, new_parent_ino, &new_name)?;
            }
            ProjFsNotification::FileOpened { rel_path }
            | ProjFsNotification::FileOverwritten { rel_path }
            | ProjFsNotification::PreDelete { rel_path, .. } => {
                let _ = normalize_projfs_path(rel_path)?;
            }
            ProjFsNotification::PreRename {
                old_rel_path,
                new_rel_path,
            } => {
                let _ = normalize_projfs_path(old_rel_path)?;
                let _ = normalize_projfs_path(new_rel_path)?;
            }
        }
        self.notifications.push(notification);
        Ok(())
    }

    fn resolve_parent_and_name(
        &mut self,
        repo: &Repository,
        norm: &str,
    ) -> Result<(u64, String), VfsError> {
        if norm.is_empty() {
            return Err(VfsError::InvalidArgument(
                "cannot operate on empty root path".into(),
            ));
        }
        match norm.rsplit_once('/') {
            Some((parent_rel, name)) => {
                let parent_attr = self.fs.getattr_path(repo, parent_rel)?;
                if parent_attr.kind != VfsNodeKind::Directory {
                    return Err(VfsError::NotDirectory(parent_rel.to_string()));
                }
                Ok((parent_attr.ino, name.to_string()))
            }
            None => Ok((ROOT_INODE, norm.to_string())),
        }
    }
}

fn normalize_projfs_path(raw: &str) -> Result<String, VfsError> {
    if raw.contains('\0') {
        return Err(VfsError::InvalidArgument("NUL byte in ProjFS path".into()));
    }
    let replaced = raw.replace('\\', "/");
    let trimmed = replaced.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(VfsError::InvalidArgument(format!(
                "path traversal not allowed: `{raw}`"
            )));
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

/// Case-insensitive Windows wildcard matcher supporting `*` and `?`.
fn wildcard_match_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_hash::ObjectFormat;
    use arks_kinetic::{ChangeUid, KineticCommitSpec, KineticStore, Visibility};
    use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry};
    use arks_oid::Oid;
    use arks_store::ObjectStore;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn test_sig() -> Signature {
        Signature {
            name: "ProjFS Tester".into(),
            email: "projfs@example.com".into(),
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

        let b_readme = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"hello projfs\n"),
            )
            .unwrap();
        let b_rs = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"fn main() {}\n"),
            )
            .unwrap();
        let src_tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![TreeEntry {
                        mode: TreeMode::File,
                        name: "main.rs".into(),
                        oid: b_rs,
                    }])
                    .unwrap()
                    .encode()
                    .unwrap(),
                ),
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
                            name: "README.md".into(),
                            oid: b_readme,
                        },
                        TreeEntry {
                            mode: TreeMode::Tree,
                            name: "src".into(),
                            oid: src_tree,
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
                    message: "seed projfs\n".into(),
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
    fn projfs_capability_probe_is_honestly_host_gated() {
        let cap = probe_projfs_capability();
        assert_eq!(cap.windows_host, cfg!(target_os = "windows"));
        assert!(!cap.projfs_driver_available);
        if !cap.windows_host {
            assert!(!cap.projfs_dll_present);
        }
        assert!(!cap.detail.is_empty());
    }

    #[test]
    fn projfs_adapter_callbacks_enumeration_hydration_and_notifications() {
        let tmp = TempDir::new().unwrap();
        let (repo, c0) = init_repo(tmp.path());
        let fs = VirtualTreeFs::open(&repo, "projfs-ws", c0).unwrap();
        let mut adapter = ProjFsAdapter::new(fs);

        // Windows backslash path lookup + hydration
        assert!(adapter.query_file_name(&repo, r"src\main.rs").unwrap());
        assert!(!adapter.query_file_name(&repo, r"src\missing.rs").unwrap());

        let info = adapter.get_placeholder_info(&repo, r"src\main.rs").unwrap();
        assert!(!info.is_directory);
        assert_eq!(info.file_size, 13);
        assert_eq!(info.file_attributes, FILE_ATTRIBUTE_NORMAL);

        let bytes = adapter.get_file_data(&repo, r"src\main.rs", 0, 64).unwrap();
        assert_eq!(bytes, b"fn main() {}\n");

        // Enumeration with pagination, wildcard filter, and restart_scan
        let enum_id = 0x1122_3344_5566_7788_u128;
        adapter
            .start_directory_enumeration(&repo, enum_id, "")
            .unwrap();
        assert_eq!(adapter.active_enumeration_count(), 1);
        let batch1 = adapter
            .get_directory_enumeration(enum_id, None, false, 1)
            .unwrap();
        assert_eq!(batch1.len(), 1);
        assert_eq!(batch1[0].name, "README.md");
        let batch2 = adapter
            .get_directory_enumeration(enum_id, None, false, 10)
            .unwrap();
        assert_eq!(batch2.len(), 1);
        assert_eq!(batch2[0].name, "src");
        assert!(batch2[0].info.is_directory);

        // Restart scan with case-insensitive wildcard
        let filtered = adapter
            .get_directory_enumeration(enum_id, Some("*.MD"), true, 10)
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "README.md");

        adapter.end_directory_enumeration(enum_id).unwrap();
        assert_eq!(adapter.active_enumeration_count(), 0);

        // Notifications: create dir, create file, modify, rename, delete
        adapter
            .handle_notification(
                &repo,
                ProjFsNotification::NewFileCreated {
                    rel_path: r"work".into(),
                    is_directory: true,
                },
            )
            .unwrap();
        adapter
            .handle_notification(
                &repo,
                ProjFsNotification::NewFileCreated {
                    rel_path: r"work\draft.txt".into(),
                    is_directory: false,
                },
            )
            .unwrap();
        adapter
            .handle_notification(
                &repo,
                ProjFsNotification::FileHandleClosedModified {
                    rel_path: r"work\draft.txt".into(),
                    new_bytes: b"updated via projfs".to_vec(),
                },
            )
            .unwrap();
        assert_eq!(
            adapter
                .get_file_data(&repo, r"work\draft.txt", 0, 64)
                .unwrap(),
            b"updated via projfs"
        );

        adapter
            .handle_notification(
                &repo,
                ProjFsNotification::FileRenamed {
                    old_rel_path: r"work\draft.txt".into(),
                    new_rel_path: r"work\final.txt".into(),
                },
            )
            .unwrap();
        assert!(!adapter.query_file_name(&repo, r"work\draft.txt").unwrap());
        assert!(adapter.query_file_name(&repo, r"work\final.txt").unwrap());

        adapter
            .handle_notification(
                &repo,
                ProjFsNotification::FileHandleClosedDeleted {
                    rel_path: r"work\final.txt".into(),
                    is_directory: false,
                },
            )
            .unwrap();
        adapter
            .handle_notification(
                &repo,
                ProjFsNotification::FileHandleClosedDeleted {
                    rel_path: r"work".into(),
                    is_directory: true,
                },
            )
            .unwrap();
        assert!(!adapter.query_file_name(&repo, "work").unwrap());
        assert_eq!(adapter.drain_notifications().len(), 6);
    }
}
