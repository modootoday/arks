//! Git LFS File Locking API server (O-8) per `.spec/sot/git-lfs-locking.sot.md`.
//!
//! Endpoints:
//! - `POST /info/lfs/locks` (create lock; 201 new, 409 conflict with existing lock)
//! - `GET  /info/lfs/locks` (list locks with optional `path`, `id`, `limit`, `cursor`)
//! - `POST /info/lfs/locks/verify` (partition locks into `ours` vs `theirs`)
//! - `POST /info/lfs/locks/{id}/unlock` (release lock by owner or `force: true` admin)

use crate::http::{HttpRequest, HttpResponse};
use crate::web_ui::store::atomic_write_file;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const LFS_JSON_CONTENT_TYPE: &str = "application/vnd.git-lfs+json";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LfsLockOwner {
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LfsLock {
    pub id: String,
    pub path: String,
    pub locked_at: String,
    pub owner: LfsLockOwner,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct LfsLocksStore {
    next_id: u64,
    locks: Vec<LfsLock>,
}

fn locks_path(git_dir: &Path) -> PathBuf {
    git_dir.join("arks-forge").join("lfs_locks.json")
}

fn load_locks(git_dir: &Path) -> LfsLocksStore {
    let p = locks_path(git_dir);
    fs::read(&p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_locks(git_dir: &Path, store: &LfsLocksStore) -> std::io::Result<()> {
    let p = locks_path(git_dir);
    let bytes = serde_json::to_vec_pretty(store).unwrap_or_else(|_| b"{}".to_vec());
    atomic_write_file(&p, &bytes)
}

fn now_rfc3339_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}Z")
}

fn lfs_json(status: u16, value: &serde_json::Value) -> HttpResponse {
    HttpResponse {
        status,
        content_type: LFS_JSON_CONTENT_TYPE.into(),
        body: serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec()),
        www_authenticate: None,
        extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
    }
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for part in query.split('&') {
        if let Some((k, v)) = part.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// Dispatch Git LFS Locking API requests under `/info/lfs/locks*`.
/// Returns `None` if `req.path` is not a locks endpoint.
pub fn handle_lfs_locks(
    git_dir: &Path,
    req: &HttpRequest,
    actor: Option<(&str, &str)>,
) -> Option<HttpResponse> {
    let path = req.path.as_str();
    let sub = path.strip_prefix("/info/lfs/locks").or_else(|| {
        let idx = path.find("/info/lfs/locks")?;
        Some(&path[idx + "/info/lfs/locks".len()..])
    })?;

    match (req.method.as_str(), sub) {
        ("GET", "" | "/") => Some(handle_list(git_dir, &req.query)),
        ("POST", "" | "/") => Some(handle_create(git_dir, req, actor)),
        ("POST", "/verify") => Some(handle_verify(git_dir, req, actor)),
        ("POST", rest) if rest.starts_with('/') && rest.ends_with("/unlock") => {
            let id = &rest[1..rest.len() - "/unlock".len()];
            Some(handle_unlock(git_dir, req, id, actor))
        }
        _ => Some(lfs_json(
            404,
            &serde_json::json!({"message": "unknown LFS locks endpoint"}),
        )),
    }
}

fn handle_list(git_dir: &Path, query: &str) -> HttpResponse {
    let store = load_locks(git_dir);
    let filter_path = query_param(query, "path");
    let filter_id = query_param(query, "id");
    let limit = query_param(query, "limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map(|n| n.clamp(1, 100));
    let cursor = query_param(query, "cursor")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);

    let filtered: Vec<&LfsLock> = store
        .locks
        .iter()
        .filter(|l| filter_path.is_none_or(|p| l.path == p))
        .filter(|l| filter_id.is_none_or(|id| l.id == id))
        .collect();

    let total = filtered.len();
    let slice: Vec<&LfsLock> = match limit {
        Some(lim) => filtered.into_iter().skip(cursor).take(lim).collect(),
        None => filtered.into_iter().skip(cursor).collect(),
    };
    let next_cursor = limit.and_then(|lim| {
        let next = cursor + slice.len();
        if next < total && lim > 0 {
            Some(next.to_string())
        } else {
            None
        }
    });
    let mut body = serde_json::json!({ "locks": slice });
    if let Some(nc) = next_cursor {
        body["next_cursor"] = serde_json::json!(nc);
    }
    lfs_json(200, &body)
}

fn handle_create(git_dir: &Path, req: &HttpRequest, actor: Option<(&str, &str)>) -> HttpResponse {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&req.body) else {
        return lfs_json(400, &serde_json::json!({"message": "invalid JSON body"}));
    };
    let Some(lock_path) = val
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return lfs_json(400, &serde_json::json!({"message": "path is required"}));
    };
    let owner = actor.map(|(u, _)| u).unwrap_or("operator").to_string();
    let mut store = load_locks(git_dir);
    if let Some(existing) = store.locks.iter().find(|l| l.path == lock_path) {
        return lfs_json(
            409,
            &serde_json::json!({
                "lock": existing,
                "message": "lock already exists"
            }),
        );
    }
    let id = store.next_id.max(1);
    store.next_id = id + 1;
    let lock = LfsLock {
        id: id.to_string(),
        path: lock_path.to_string(),
        locked_at: now_rfc3339_utc(),
        owner: LfsLockOwner { name: owner },
    };
    store.locks.push(lock.clone());
    if let Err(e) = save_locks(git_dir, &store) {
        return lfs_json(
            500,
            &serde_json::json!({"message": format!("failed to persist lock: {e}")}),
        );
    }
    lfs_json(201, &serde_json::json!({ "lock": lock }))
}

fn handle_verify(git_dir: &Path, req: &HttpRequest, actor: Option<(&str, &str)>) -> HttpResponse {
    let store = load_locks(git_dir);
    let current_user = actor.map(|(u, _)| u).unwrap_or("operator");
    let parsed = serde_json::from_slice::<serde_json::Value>(&req.body).ok();
    let limit = parsed
        .as_ref()
        .and_then(|v| v.get("limit"))
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, 100));
    let mut ours = Vec::new();
    let mut theirs = Vec::new();
    for l in store.locks {
        if l.owner.name == current_user {
            ours.push(l);
        } else {
            theirs.push(l);
        }
    }
    if let Some(lim) = limit {
        ours.truncate(lim);
        theirs.truncate(lim);
    }
    lfs_json(200, &serde_json::json!({ "ours": ours, "theirs": theirs }))
}

fn handle_unlock(
    git_dir: &Path,
    req: &HttpRequest,
    id: &str,
    actor: Option<(&str, &str)>,
) -> HttpResponse {
    let force = serde_json::from_slice::<serde_json::Value>(&req.body)
        .ok()
        .and_then(|v| v.get("force").and_then(|f| f.as_bool()))
        .unwrap_or(false);
    let (current_user, role) = actor.unwrap_or(("operator", "admin"));
    let mut store = load_locks(git_dir);
    let Some(pos) = store.locks.iter().position(|l| l.id == id) else {
        return lfs_json(404, &serde_json::json!({"message": "lock not found"}));
    };
    let is_owner = store.locks[pos].owner.name == current_user;
    if !is_owner && !(force && role == "admin") {
        return lfs_json(
            403,
            &serde_json::json!({"message": "cannot unlock another user's lock without admin force"}),
        );
    }
    let removed = store.locks.remove(pos);
    if let Err(e) = save_locks(git_dir, &store) {
        return lfs_json(
            500,
            &serde_json::json!({"message": format!("failed to persist unlock: {e}")}),
        );
    }
    lfs_json(200, &serde_json::json!({ "lock": removed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfs_locks_create_conflict_verify_and_unlock_roundtrip() {
        let dir = tempfile::TempDir::new().unwrap();

        // Create lock as alice -> 201
        let create_req = HttpRequest::new(
            "POST",
            "/info/lfs/locks",
            "",
            br#"{"path":"assets/hero.png"}"#.to_vec(),
        );
        let r1 = handle_lfs_locks(dir.path(), &create_req, Some(("alice", "maintainer"))).unwrap();
        assert_eq!(r1.status, 201);
        assert_eq!(r1.content_type, LFS_JSON_CONTENT_TYPE);
        let v1: serde_json::Value = serde_json::from_slice(&r1.body).unwrap();
        let lock_id = v1["lock"]["id"].as_str().unwrap().to_string();

        // Duplicate create -> 409 conflict with existing lock
        let r2 = handle_lfs_locks(dir.path(), &create_req, Some(("bob", "maintainer"))).unwrap();
        assert_eq!(r2.status, 409);

        // Verify as bob -> in theirs; as alice -> in ours
        let ver_req = HttpRequest::new("POST", "/info/lfs/locks/verify", "", b"{}".to_vec());
        let vb = handle_lfs_locks(dir.path(), &ver_req, Some(("bob", "maintainer"))).unwrap();
        let vb_json: serde_json::Value = serde_json::from_slice(&vb.body).unwrap();
        assert_eq!(vb_json["ours"].as_array().unwrap().len(), 0);
        assert_eq!(vb_json["theirs"].as_array().unwrap().len(), 1);

        // Bob cannot unlock alice's lock -> 403
        let unlock_path = format!("/info/lfs/locks/{lock_id}/unlock");
        let u_bob = HttpRequest::new("POST", &unlock_path, "", b"{}".to_vec());
        assert_eq!(
            handle_lfs_locks(dir.path(), &u_bob, Some(("bob", "maintainer")))
                .unwrap()
                .status,
            403
        );

        // Alice unlocks her own lock -> 200
        let u_alice = HttpRequest::new("POST", &unlock_path, "", b"{}".to_vec());
        assert_eq!(
            handle_lfs_locks(dir.path(), &u_alice, Some(("alice", "maintainer")))
                .unwrap()
                .status,
            200
        );
    }
}
