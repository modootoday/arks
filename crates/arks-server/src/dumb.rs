//! Dumb HTTP static paths + `update-server-info`.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-http> (dumb clients / dumb server),
//! <https://git-scm.com/docs/git-update-server-info>.
//! Dumb-HTTP-only as the sole claimed server path remains forbidden ([[sot:root/arks-server]]).

use crate::advertise::is_internal_arks_ref;
use crate::error::ServerError;
use arks_object::loose_rel_path;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Write `info/refs` and `objects/info/packs` for dumb HTTP clients.
pub fn update_server_info(repo: &Repository) -> Result<(), ServerError> {
    let git_dir = repo.git_dir();
    let info_dir = git_dir.join("info");
    fs::create_dir_all(&info_dir)?;
    let refs_body = dumb_info_refs_body(repo)?;
    atomic_write(&info_dir.join("refs"), &refs_body)?;

    let objects_info = git_dir.join("objects/info");
    fs::create_dir_all(&objects_info)?;
    let packs_body = dumb_packs_list(git_dir)?;
    atomic_write(&objects_info.join("packs"), &packs_body)?;
    Ok(())
}

/// Build dumb `info/refs` body (TAB-separated; no HEAD; C-locale sort; `refs/arks/*` hidden).
pub fn dumb_info_refs_body(repo: &Repository) -> Result<Vec<u8>, ServerError> {
    let mut refs = repo
        .refs()
        .list_refs("refs/")
        .map_err(|e| ServerError::Msg(e.to_string()))?;
    refs.retain(|(name, _)| !is_internal_arks_ref(name));
    refs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Vec::new();
    for (name, oid) in refs {
        // Peeled tags (`name^{}`) not claimed in first dumb ship — direct refs only.
        writeln!(out, "{}\t{name}", oid.to_hex()).map_err(|e| ServerError::Io(e.to_string()))?;
    }
    Ok(out)
}

fn filter_dumb_info_refs_bytes(raw: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(raw);
    let mut out = Vec::with_capacity(raw.len());
    for line in text.lines() {
        let hide = line
            .split_once('\t')
            .is_some_and(|(_, name)| is_internal_arks_ref(name.trim()));
        if !hide {
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
        }
    }
    out
}

fn dumb_packs_list(git_dir: &Path) -> Result<Vec<u8>, ServerError> {
    let pack_dir = git_dir.join("objects/pack");
    let mut names = Vec::new();
    if pack_dir.is_dir() {
        for entry in fs::read_dir(&pack_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let whole = entry.path().with_extension("idx").is_file();
            if name.starts_with("pack-") && name.ends_with(".pack") && whole {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    let mut out = Vec::new();
    for name in names {
        // git-update-server-info: "P pack-<hash>.pack"
        writeln!(out, "P {name}").map_err(|e| ServerError::Io(e.to_string()))?;
    }
    Ok(out)
}

/// Resolve a dumb HTTP GET path under the repository to bytes + content-type.
///
/// Paths are relative to `$GIT_URL` (e.g. `info/refs`, `objects/ab/cd…`,
/// `objects/info/packs`, `objects/pack/pack-….pack`).
pub fn serve_dumb_path(
    repo: &Repository,
    rel: &str,
) -> Result<Option<(String, Vec<u8>)>, ServerError> {
    let rel = rel.trim_start_matches('/');
    let git_dir = repo.git_dir();
    // Dumb clients also GET `$GIT_URL/HEAD` (plain text) for default branch checkout.
    if rel == "HEAD" || rel.ends_with("/HEAD") {
        let path = git_dir.join("HEAD");
        if path.is_file() {
            return Ok(Some(("text/plain".into(), fs::read(path)?)));
        }
        return Ok(None);
    }
    // Loose ref GETs (git-http-push / CAS-over-DAV re-read under LOCK).
    // Require strict Git refname validity (`//`, `/./`, `..`, `.lock` rejected) and
    // ASCII case-insensitive `refs/` check so `GET /REFS/ARKS/...` cannot bypass
    // internal `refs/arks/*` isolation on case-insensitive filesystems (`INT-S02`).
    if rel
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("refs/"))
    {
        if !rel.starts_with("refs/")
            || !arks_refs::is_valid_refname(rel)
            || is_internal_arks_ref(rel)
        {
            return Ok(None);
        }
        let path = git_dir.join(rel);
        if path.is_file() {
            return Ok(Some(("text/plain".into(), fs::read(path)?)));
        }
        return Ok(None);
    }
    if rel == "info/refs" || rel.ends_with("/info/refs") {
        // Prefer on-disk file (after update-server-info); else generate.
        let path = git_dir.join("info/refs");
        let body = if path.is_file() {
            let raw = fs::read(&path)?;
            filter_dumb_info_refs_bytes(&raw)
        } else {
            dumb_info_refs_body(repo)?
        };
        return Ok(Some(("text/plain; charset=utf-8".into(), body)));
    }
    if rel == "objects/info/packs" || rel.ends_with("/objects/info/packs") {
        let path = git_dir.join("objects/info/packs");
        let body = if path.is_file() {
            fs::read(&path)?
        } else {
            dumb_packs_list(git_dir)?
        };
        return Ok(Some(("text/plain; charset=utf-8".into(), body)));
    }
    if let Some(rest) = strip_objects_prefix(rel) {
        if let Some(name) = rest.strip_prefix("pack/") {
            if !is_safe_pack_name(name) {
                return Ok(None);
            }
            let path = git_dir.join("objects/pack").join(name);
            if path.is_file() {
                let ct = if name.ends_with(".idx") {
                    "application/x-git-packed-idx"
                } else {
                    "application/x-git-packed-objects"
                };
                return Ok(Some((ct.into(), fs::read(path)?)));
            }
            return Ok(None);
        }
        // Loose object: XX/rest (40 hex SHA-1 or 64 hex SHA-256).
        if let Some(oid) = parse_loose_rel(rest) {
            let path = git_dir.join("objects").join(loose_rel_path(&oid));
            if path.is_file() {
                return Ok(Some((
                    "application/x-git-loose-object".into(),
                    fs::read(path)?,
                )));
            }
        }
    }
    Ok(None)
}

fn strip_objects_prefix(rel: &str) -> Option<&str> {
    if let Some(rest) = rel.strip_prefix("objects/") {
        return Some(rest);
    }
    // Allow "/repo.git/objects/…" style by finding `/objects/`.
    if let Some(idx) = rel.find("/objects/") {
        return Some(&rel[idx + "/objects/".len()..]);
    }
    None
}

fn parse_loose_rel(rest: &str) -> Option<Oid> {
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() != 2 || parts[0].len() != 2 {
        return None;
    }
    let hex = format!("{}{}", parts[0], parts[1]);
    if (hex.len() != 40 && hex.len() != 64) || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Oid::from_hex(&hex).ok()
}

fn is_safe_pack_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && (name.ends_with(".pack") || name.ends_with(".idx"))
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<(), ServerError> {
    let tmp = PathBuf::from(format!("{}.tmp-arks", path.display()));
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_store::{ObjectFormat, ObjectStore};
    use tempfile::TempDir;

    #[test]
    fn dumb_info_refs_and_loose_ref_get_hide_internal_arks_refs() {
        let dir = TempDir::new().unwrap();
        let git = dir.path();
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let mut repo = Repository::open(git).unwrap();
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"dumb\n".to_vec()),
            )
            .unwrap();
        let tree = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "a.txt".into(),
            oid: blob,
        }])
        .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
            )
            .unwrap();
        let sig = Signature {
            name: "arks".into(),
            email: "arks@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: tree_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "init\n".into(),
        };
        let oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &oid, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/arks/keep/pin1", &oid, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/arks/fabric/alice/change1", &oid, None)
            .unwrap();

        let body = String::from_utf8_lossy(&dumb_info_refs_body(&repo).unwrap()).into_owned();
        assert!(body.contains("refs/heads/main"), "{body}");
        assert!(!body.contains("refs/arks/"), "{body}");

        assert!(serve_dumb_path(&repo, "refs/heads/main").unwrap().is_some());
        assert!(
            serve_dumb_path(&repo, "refs/arks/keep/pin1")
                .unwrap()
                .is_none()
        );
        assert!(
            serve_dumb_path(&repo, "refs/arks/fabric/alice/change1")
                .unwrap()
                .is_none()
        );

        // Path normalization, case-folding, and `.lock` bypasses must all be rejected.
        fs::write(
            git.join("refs/heads/main.lock"),
            format!("{}\n", oid.to_hex()),
        )
        .unwrap();
        for blocked in [
            "refs/./arks/keep/pin1",
            "refs//arks/keep/pin1",
            "refs/ARKS/keep/pin1",
            "REFS/ARKS/keep/pin1",
            "REFS/HEADS/main",
            "refs/heads/../arks/keep/pin1",
            "refs/heads/main.lock",
        ] {
            assert!(
                serve_dumb_path(&repo, blocked).unwrap().is_none(),
                "dumb loose-ref read must reject '{blocked}'"
            );
        }

        let raw_info = format!(
            "{}\trefs/heads/main\n{}\trefs/ARKS/keep/pin1\n{}\tREFS/ARKS/fabric/alice/change1\n",
            oid.to_hex(),
            oid.to_hex(),
            oid.to_hex()
        );
        let filtered =
            String::from_utf8_lossy(&filter_dumb_info_refs_bytes(raw_info.as_bytes())).into_owned();
        assert!(filtered.contains("refs/heads/main"), "{filtered}");
        assert!(
            !filtered.to_ascii_lowercase().contains("refs/arks/"),
            "{filtered}"
        );
    }
}
