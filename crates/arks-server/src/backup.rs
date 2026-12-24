//! Online crash-consistent backup and verified restore for `arks serve`
//! (governed by `serve-operations.sot.md` SO-BAK-1 and SO-BAK-2).
//!
//! Ordering guarantee:
//! 1. Acquire `ForgeStore::lock_mut` and copy `store.json` atomically.
//! 2. Copy ref snapshot (`HEAD`, `packed-refs`, `refs/`).
//! 3. Copy `objects/pack/` **before** loose objects so every snapshotted ref stays reachable.
//! 4. Write SHA-256 `manifest.json` atomically.
//!
//! Restore verifies every SHA-256 entry and runs a native `arks_repo::Repository::open`
//! connectivity check without spawning stock `git`.

use crate::error::ServerError;
use crate::web_ui::store::ForgeStore;
use arks_repo::Repository;
use arks_store::ObjectStore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const BACKUP_MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestFile {
    pub rel_path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub schema_version: u32,
    pub created_at: u64,
    pub multi_repo: bool,
    pub repos: Vec<String>,
    pub files: Vec<ManifestFile>,
}

#[derive(Debug, Clone)]
pub struct RestoreReport {
    pub files_verified: usize,
    pub repos_verified: usize,
    pub restored_to: Option<PathBuf>,
}

/// Create an online crash-consistent backup of a single repository or multi-repo root.
pub fn backup_server_data(
    data_dir: &Path,
    out_dir: &Path,
    multi_repo: bool,
) -> Result<BackupManifest, ServerError> {
    if !data_dir.is_dir() {
        return Err(ServerError::Msg(format!(
            "backup source is not a directory: {}",
            data_dir.display()
        )));
    }
    let payload_root = out_dir.join("data");
    fs::create_dir_all(&payload_root)?;

    let mut repos: Vec<String> = Vec::new();
    let mut files: Vec<ManifestFile> = Vec::new();

    if multi_repo {
        // Snapshot global auth store under lock if present.
        let global_auth = data_dir.join(".arks-global-auth");
        if global_auth.is_dir() {
            let _tx = ForgeStore::lock_mut(&global_auth);
            let dst = payload_root.join(".arks-global-auth");
            copy_dir_recursive(&global_auth, &dst, &payload_root, &mut files)?;
        }
        // Discover bare repositories (top-level or owner/repo).
        let mut repo_dirs: Vec<(String, PathBuf)> = Vec::new();
        discover_repos(data_dir, Path::new(""), &mut repo_dirs)?;
        repo_dirs.sort_by(|a, b| a.0.cmp(&b.0));
        for (rel, repo_path) in repo_dirs {
            let dst = payload_root.join(&rel);
            backup_single_repo(&repo_path, &dst, &payload_root, &mut files)?;
            repos.push(rel);
        }
    } else {
        backup_single_repo(data_dir, &payload_root, &payload_root, &mut files)?;
        repos.push(".".into());
    }

    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    let created_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let manifest = BackupManifest {
        schema_version: BACKUP_MANIFEST_VERSION,
        created_at,
        multi_repo,
        repos,
        files,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| ServerError::Msg(format!("serialize manifest: {e}")))?;
    write_atomic(&out_dir.join("manifest.json"), &manifest_bytes)?;
    Ok(manifest)
}

/// Verify a backup directory's SHA-256 manifest and native repository connectivity,
/// and optionally restore it into `target_dir`.
pub fn restore_server_data(
    backup_dir: &Path,
    target_dir: Option<&Path>,
    verify_only: bool,
) -> Result<RestoreReport, ServerError> {
    let manifest_path = backup_dir.join("manifest.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| ServerError::Msg(format!("read manifest.json: {e}")))?;
    let manifest: BackupManifest = serde_json::from_str(&raw)
        .map_err(|e| ServerError::Msg(format!("parse manifest.json: {e}")))?;
    if manifest.schema_version > BACKUP_MANIFEST_VERSION {
        return Err(ServerError::Msg(format!(
            "unsupported backup manifest schema_version {} (supported {})",
            manifest.schema_version, BACKUP_MANIFEST_VERSION
        )));
    }

    let payload_root = backup_dir.join("data");
    for entry in &manifest.files {
        if entry.rel_path.contains("..") || Path::new(&entry.rel_path).is_absolute() {
            return Err(ServerError::Msg(format!(
                "unsafe path in manifest: {}",
                entry.rel_path
            )));
        }
        let full = payload_root.join(&entry.rel_path);
        let bytes = fs::read(&full).map_err(|e| {
            ServerError::Msg(format!("missing backed-up file {}: {e}", entry.rel_path))
        })?;
        let digest = sha256_hex(&bytes);
        if digest != entry.sha256 || bytes.len() as u64 != entry.size {
            return Err(ServerError::Msg(format!(
                "checksum mismatch for {} (expected {}, got {})",
                entry.rel_path, entry.sha256, digest
            )));
        }
    }

    // Native connectivity check on every backed-up repository (zero git subprocess).
    for rel in &manifest.repos {
        let repo_dir = if rel == "." {
            payload_root.clone()
        } else {
            payload_root.join(rel)
        };
        verify_repo_connectivity(&repo_dir)?;
    }

    if verify_only {
        return Ok(RestoreReport {
            files_verified: manifest.files.len(),
            repos_verified: manifest.repos.len(),
            restored_to: None,
        });
    }

    let target = target_dir.ok_or_else(|| {
        ServerError::Msg("restore requires --to <dir> unless --verify is set".into())
    })?;
    fs::create_dir_all(target)?;
    for entry in &manifest.files {
        let src = payload_root.join(&entry.rel_path);
        let dst = target.join(&entry.rel_path);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = fs::read(&src)?;
        write_atomic(&dst, &bytes)?;
    }
    for rel in &manifest.repos {
        let repo_dir = if rel == "." {
            target.to_path_buf()
        } else {
            target.join(rel)
        };
        fs::create_dir_all(repo_dir.join("objects"))?;
        fs::create_dir_all(repo_dir.join("refs/heads"))?;
        verify_repo_connectivity(&repo_dir)?;
    }

    Ok(RestoreReport {
        files_verified: manifest.files.len(),
        repos_verified: manifest.repos.len(),
        restored_to: Some(target.to_path_buf()),
    })
}

fn verify_repo_connectivity(repo_dir: &Path) -> Result<(), ServerError> {
    let repo = Repository::open(repo_dir)
        .map_err(|e| ServerError::Msg(format!("native repo open {}: {e}", repo_dir.display())))?;
    // Verify ForgeStore (if present) parses cleanly and is not corrupt.
    let store = ForgeStore::load_shared(repo.common_dir());
    if store.corrupt {
        return Err(ServerError::Msg(format!(
            "corrupt forge store in {}",
            repo_dir.display()
        )));
    }
    // Verify every ref resolves to an existing object in the ODB when non-empty.
    if let Ok(refs) = repo.refs().list_refs("refs/") {
        for (name, oid) in refs {
            if repo.store().get(&oid).is_err() {
                return Err(ServerError::Msg(format!(
                    "dangling ref {name} -> {oid} in {}",
                    repo_dir.display()
                )));
            }
        }
    }
    Ok(())
}

fn backup_single_repo(
    repo_dir: &Path,
    dst_dir: &Path,
    payload_root: &Path,
    files: &mut Vec<ManifestFile>,
) -> Result<(), ServerError> {
    fs::create_dir_all(dst_dir)?;
    // 1. Lock ForgeStore and snapshot canonical `arks/` (v2 forge + kinetic) and legacy `arks-forge/` atomically.
    {
        let _tx = ForgeStore::lock_mut(repo_dir);
        for dir_name in ["arks", "arks-forge"] {
            let forge_dir = repo_dir.join(dir_name);
            if forge_dir.is_dir() {
                copy_dir_recursive(&forge_dir, &dst_dir.join(dir_name), payload_root, files)?;
            }
        }
    }
    // 2. Snapshot top-level metadata & refs (`HEAD`, `config`, `description`, `packed-refs`, `refs/`).
    copy_refs(repo_dir, dst_dir, payload_root, files, &mut || {})?;
    // 3. Snapshot objects: packfiles BEFORE loose objects (crash-consistent reachability).
    let objects_dir = repo_dir.join("objects");
    if objects_dir.is_dir() {
        let dst_objects = dst_dir.join("objects");
        fs::create_dir_all(&dst_objects)?;
        let pack_dir = objects_dir.join("pack");
        if pack_dir.is_dir() {
            copy_dir_recursive(&pack_dir, &dst_objects.join("pack"), payload_root, files)?;
        }
        let info_dir = objects_dir.join("info");
        if info_dir.is_dir() {
            copy_dir_recursive(&info_dir, &dst_objects.join("info"), payload_root, files)?;
        }
        for entry in fs::read_dir(&objects_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == "pack" || name_str == "info" {
                continue;
            }
            let p = entry.path();
            if p.is_dir() {
                copy_dir_recursive(&p, &dst_objects.join(&name), payload_root, files)?;
            }
        }
    }
    // 4. Snapshot LFS objects if present.
    let lfs_dir = repo_dir.join("lfs");
    if lfs_dir.is_dir() {
        copy_dir_recursive(&lfs_dir, &dst_dir.join("lfs"), payload_root, files)?;
    }
    Ok(())
}

fn discover_repos(
    root: &Path,
    rel_prefix: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), ServerError> {
    let cur = if rel_prefix.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel_prefix)
    };
    for entry in fs::read_dir(&cur)? {
        let entry = entry?;
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let rel = if rel_prefix.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel_prefix.join(&name)
        };
        if p.join("HEAD").is_file() && p.join("objects").is_dir() {
            out.push((rel.to_string_lossy().replace('\\', "/"), p));
        } else if rel_prefix.as_os_str().is_empty() {
            // Check one level deeper for `owner/repo.git`.
            discover_repos(root, &rel, out)?;
        }
    }
    Ok(())
}

fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    payload_root: &Path,
    files: &mut Vec<ManifestFile>,
) -> Result<(), ServerError> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        // Skip lockfiles and temporary sibling files.
        if name_str.ends_with(".lock") || name_str.contains(".tmp.") {
            continue;
        }
        let sp = entry.path();
        let dp = dst.join(&name);
        if sp.is_dir() {
            copy_dir_recursive(&sp, &dp, payload_root, files)?;
        } else if sp.is_file() {
            copy_file_hashed(&sp, &dp, payload_root, files)?;
        }
    }
    Ok(())
}

fn copy_file_hashed(
    src: &Path,
    dst: &Path,
    payload_root: &Path,
    files: &mut Vec<ManifestFile>,
) -> Result<(), ServerError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = fs::read(src)?;
    write_atomic(dst, &bytes)?;
    let rel = dst
        .strip_prefix(payload_root)
        .unwrap_or(dst)
        .to_string_lossy()
        .replace('\\', "/");
    files.push(ManifestFile {
        rel_path: rel,
        size: bytes.len() as u64,
        sha256: sha256_hex(&bytes),
    });
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp.bak");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let digest = h.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// `refs/` first, then `packed-refs`: a ref that `pack-refs` moves meanwhile is then in one of
/// the two (#1527). `between` runs between them, so that a test can do that move.
fn copy_refs(
    repo_dir: &Path,
    dst_dir: &Path,
    payload_root: &Path,
    files: &mut Vec<ManifestFile>,
    between: &mut dyn FnMut(),
) -> Result<(), ServerError> {
    let refs_dir = repo_dir.join("refs");
    if refs_dir.is_dir() {
        copy_dir_recursive(&refs_dir, &dst_dir.join("refs"), payload_root, files)?;
    }
    between();
    for name in ["HEAD", "config", "description", "packed-refs"] {
        let src = repo_dir.join(name);
        if src.is_file() {
            copy_file_hashed(&src, &dst_dir.join(name), payload_root, files)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn init_bare(dir: &Path) {
        fs::create_dir_all(dir.join("objects/pack")).unwrap();
        fs::create_dir_all(dir.join("refs/heads")).unwrap();
        fs::write(dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            dir.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
        )
        .unwrap();
    }

    #[test]
    fn a_ref_that_is_packed_meanwhile_is_in_the_backup() {
        let (src, bak) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        init_bare(src.path());
        let oid = arks_oid::Oid::from_hex(&"1".repeat(40)).unwrap();
        let mut repo = Repository::open(src.path()).unwrap();
        repo.refs_mut()
            .update("refs/heads/topic", &oid, None)
            .unwrap();
        copy_refs(
            src.path(),
            bak.path(),
            bak.path(),
            &mut Vec::new(),
            &mut || {
                repo.refs_mut().pack_refs_all().unwrap();
                assert!(!src.path().join("refs/heads/topic").exists());
            },
        )
        .unwrap();
        fs::create_dir_all(bak.path().join("objects")).unwrap();
        let copy = Repository::open(bak.path()).unwrap();
        assert_eq!(copy.refs().resolve("refs/heads/topic").unwrap(), oid);
    }

    #[test]
    fn backup_verify_restore_roundtrip_and_tamper_detection() {
        let src = TempDir::new().unwrap();
        init_bare(src.path());
        ForgeStore::update(src.path(), |s| {
            s.create_issue(
                "Backup Issue".into(),
                "body".into(),
                "alice".into(),
                Vec::new(),
                None,
            );
        })
        .unwrap();

        let bak = TempDir::new().unwrap();
        let manifest = backup_server_data(src.path(), bak.path(), false).unwrap();
        assert_eq!(manifest.schema_version, BACKUP_MANIFEST_VERSION);
        assert_eq!(manifest.repos, vec!["."]);
        assert!(
            manifest
                .files
                .iter()
                .any(|f| f.rel_path == "arks/forge/store.json")
        );

        // Verify-only succeeds.
        let ver = restore_server_data(bak.path(), None, true).unwrap();
        assert_eq!(ver.repos_verified, 1);
        assert!(ver.files_verified >= 3);

        // Full restore into fresh directory preserves issues and opens natively.
        let restored = TempDir::new().unwrap();
        let rep = restore_server_data(bak.path(), Some(restored.path()), false).unwrap();
        assert_eq!(rep.repos_verified, 1);
        let restored_store = ForgeStore::load_shared(restored.path());
        assert_eq!(restored_store.issues.len(), 1);
        assert_eq!(restored_store.issues[0].title, "Backup Issue");

        // Tampering with a backed-up file fails closed on verify.
        fs::write(bak.path().join("data/HEAD"), b"tampered\n").unwrap();
        let err = restore_server_data(bak.path(), None, true).unwrap_err();
        assert!(
            err.to_string().contains("checksum mismatch"),
            "unexpected error: {err}"
        );
    }
}
