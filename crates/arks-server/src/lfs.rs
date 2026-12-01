//! Native Git LFS server endpoints for `arks serve` (`info/lfs`, E7).
//!
//! Primary references:
//! - <https://github.com/git-lfs/git-lfs/blob/main/docs/api/batch.md>
//! - <https://github.com/git-lfs/git-lfs/blob/main/docs/api/basic-transfers.md>
//!
//! Spec: `sot:root/v0-2-0-scope-expansion` §2.7 (E7).

use crate::error::ServerError;
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

pub const LFS_MEDIA_TYPE: &str = "application/vnd.git-lfs+json";
/// Prefix for ephemeral Bearer tokens minted by SSH `git-lfs-authenticate`.
pub const SSH_LFS_TOKEN_PREFIX: &str = "arks_lfs_";
/// Upper bound on tracked in-memory SSH LFS tokens to prevent unbounded growth.
const MAX_SSH_LFS_TOKENS: usize = 4096;

struct LfsScopedToken {
    repo_dir: PathBuf,
    op_upload: bool,
    expires_at: Instant,
    user: String,
}

static SSH_LFS_TOKENS: OnceLock<Mutex<HashMap<String, LfsScopedToken>>> = OnceLock::new();

fn ssh_lfs_token_registry() -> &'static Mutex<HashMap<String, LfsScopedToken>> {
    SSH_LFS_TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn canonical_repo_key(repo_dir: &Path) -> PathBuf {
    fs::canonicalize(repo_dir).unwrap_or_else(|_| repo_dir.to_path_buf())
}

fn extract_ssh_lfs_bearer_token(auth_header: Option<&str>) -> Option<&str> {
    let raw = auth_header?.trim();
    let scheme = raw.get(..7)?;
    if !scheme.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let token = raw[7..].trim();
    if token.is_empty() || !token.starts_with(SSH_LFS_TOKEN_PREFIX) {
        return None;
    }
    Some(token)
}

/// Returns `true` if `auth_header` carries a `Bearer arks_lfs_...` token.
pub fn is_ssh_lfs_bearer_header(auth_header: &str) -> bool {
    extract_ssh_lfs_bearer_token(Some(auth_header)).is_some()
}

/// Register a short-lived SSH `git-lfs-authenticate` Bearer token scoped to
/// `canonical_repo_dir` and operation (`op_upload == true` allows upload + download;
/// `op_upload == false` is strictly read-only).
pub fn register_ssh_lfs_token(
    token: impl Into<String>,
    canonical_repo_dir: &Path,
    op_upload: bool,
    ttl_secs: u64,
) {
    register_ssh_lfs_token_for_user(token, canonical_repo_dir, op_upload, ttl_secs, None);
}

/// Like [`register_ssh_lfs_token`], attaching the resolved SSH username when available.
pub fn register_ssh_lfs_token_for_user(
    token: impl Into<String>,
    canonical_repo_dir: &Path,
    op_upload: bool,
    ttl_secs: u64,
    user: Option<&str>,
) {
    let token = token.into();
    if ttl_secs == 0 || !token.starts_with(SSH_LFS_TOKEN_PREFIX) {
        return;
    }
    let now = Instant::now();
    let expires_at = now
        .checked_add(Duration::from_secs(ttl_secs))
        .unwrap_or(now);
    let entry = LfsScopedToken {
        repo_dir: canonical_repo_key(canonical_repo_dir),
        op_upload,
        expires_at,
        user: user
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("ssh-lfs")
            .to_string(),
    };
    let mut map = ssh_lfs_token_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| v.expires_at > now);
    if map.len() >= MAX_SSH_LFS_TOKENS && !map.contains_key(&token) {
        if let Some(evict_key) = map
            .iter()
            .min_by_key(|(_, v)| v.expires_at)
            .map(|(k, _)| k.clone())
        {
            map.remove(&evict_key);
        }
    }
    map.insert(token, entry);
}

/// Verify an `Authorization: Bearer arks_lfs_...` header against the in-memory SSH LFS
/// token registry, enforcing expiry, repository scope, and write/read scope using
/// constant-time token comparison. Returns the bound username on success.
pub fn verify_ssh_lfs_bearer(
    auth_header: Option<&str>,
    repo_common_dir: &Path,
    is_write_request: bool,
) -> Option<String> {
    let presented = extract_ssh_lfs_bearer_token(auth_header)?;
    let target_repo = canonical_repo_key(repo_common_dir);
    let now = Instant::now();
    let mut map = ssh_lfs_token_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| v.expires_at > now);

    let mut matched: Option<(PathBuf, bool, String)> = None;
    for (stored_token, entry) in map.iter() {
        let same_token = stored_token.len() == presented.len()
            && bool::from(stored_token.as_bytes().ct_eq(presented.as_bytes()));
        if same_token {
            matched = Some((entry.repo_dir.clone(), entry.op_upload, entry.user.clone()));
        }
    }
    let (token_repo, op_upload, user) = matched?;
    if token_repo != target_repo {
        return None;
    }
    if is_write_request && !op_upload {
        return None;
    }
    Some(user)
}

/// Returns `true` if `path` targets a Git LFS endpoint under `/info/lfs/`.
pub fn is_lfs_path(path: &str) -> bool {
    path.contains("/info/lfs/")
}

/// Classify whether an LFS HTTP request requires write (`upload`) permission.
///
/// `GET`/`HEAD` and `POST .../info/lfs/objects/batch` with `"operation":"download"`
/// are read-only; `PUT`, `POST .../info/lfs/verify`, `POST .../info/lfs/objects/batch`
/// with `"operation":"upload"` (or unparseable/other operations), and any other method
/// fail closed as write requests.
pub fn is_lfs_write_request(req: &HttpRequest) -> bool {
    let Some(idx) = req.path.find("/info/lfs/") else {
        return true;
    };
    let sub = &req.path[idx + "/info/lfs/".len()..];
    if req.method.eq_ignore_ascii_case("GET") || req.method.eq_ignore_ascii_case("HEAD") {
        return false;
    }
    if req.method.eq_ignore_ascii_case("POST") && sub == "objects/batch" {
        if let Ok(v) = serde_json::from_slice::<Value>(&req.body) {
            if v.get("operation").and_then(Value::as_str) == Some("download") {
                return false;
            }
        }
        return true;
    }
    true
}

fn is_valid_oid(oid: &str) -> bool {
    oid.len() == 64 && oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn lfs_object_path(repo: &Repository, oid: &str) -> Result<PathBuf, ServerError> {
    if !is_valid_oid(oid) {
        return Err(ServerError::Protocol(format!("invalid LFS oid: {oid}")));
    }
    Ok(repo
        .common_dir()
        .join("lfs")
        .join("objects")
        .join(&oid[0..2])
        .join(&oid[2..4])
        .join(oid))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn json_resp(status: u16, v: &Value) -> HttpResponse {
    HttpResponse {
        status,
        content_type: LFS_MEDIA_TYPE.into(),
        body: v.to_string().into_bytes(),
        www_authenticate: None,
        extra_headers: Vec::new(),
    }
}

/// Dispatch `POST .../info/lfs/objects/batch`, `PUT|GET .../info/lfs/objects/<oid>`,
/// and `POST .../info/lfs/verify` behind `arks-server` auth.
pub fn handle_lfs(
    repo: &Repository,
    req: &HttpRequest,
    scheme: &str,
) -> Result<HttpResponse, ServerError> {
    let Some(idx) = req.path.find("/info/lfs/") else {
        return Ok(json_resp(404, &json!({ "message": "not found" })));
    };
    let repo_prefix = &req.path[..idx];
    let sub = &req.path[idx + "/info/lfs/".len()..];

    if req.method == "POST" && sub == "objects/batch" {
        return handle_batch(repo, req, scheme, repo_prefix);
    }
    if req.method == "POST" && sub == "verify" {
        return handle_verify(repo, req);
    }
    if let Some(oid) = sub.strip_prefix("objects/") {
        if !is_valid_oid(oid) {
            return Ok(json_resp(422, &json!({ "message": "invalid oid" })));
        }
        return match req.method.as_str() {
            "PUT" => handle_put_object(repo, req, oid),
            "GET" => handle_get_object(repo, oid),
            _ => Ok(json_resp(405, &json!({ "message": "method not allowed" }))),
        };
    }

    Ok(json_resp(
        404,
        &json!({ "message": "unknown LFS endpoint" }),
    ))
}

fn handle_batch(
    repo: &Repository,
    req: &HttpRequest,
    scheme: &str,
    repo_prefix: &str,
) -> Result<HttpResponse, ServerError> {
    let v: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            return Ok(json_resp(
                422,
                &json!({ "message": format!("invalid batch JSON: {e}") }),
            ));
        }
    };
    let op = v.get("operation").and_then(Value::as_str).unwrap_or("");
    if op != "download" && op != "upload" {
        return Ok(json_resp(
            422,
            &json!({ "message": format!("unsupported operation: {op}") }),
        ));
    }
    let Some(objs) = v.get("objects").and_then(Value::as_array) else {
        return Ok(json_resp(
            422,
            &json!({ "message": "missing objects array" }),
        ));
    };

    let host = req.host.as_deref().unwrap_or("127.0.0.1");
    let base_lfs = format!("{scheme}://{host}{repo_prefix}/info/lfs");
    let auth_header = req.authorization.as_deref();

    let mut out_objs = Vec::with_capacity(objs.len());
    for item in objs {
        let Some(oid) = item.get("oid").and_then(Value::as_str) else {
            return Ok(json_resp(422, &json!({ "message": "object missing oid" })));
        };
        let Some(size) = item.get("size").and_then(Value::as_u64) else {
            return Ok(json_resp(422, &json!({ "message": "object missing size" })));
        };
        if !is_valid_oid(oid) {
            out_objs.push(json!({
                "oid": oid,
                "size": size,
                "error": { "code": 422, "message": "invalid oid" }
            }));
            continue;
        }
        let path = lfs_object_path(repo, oid)?;
        let exists = path.is_file();
        let make_action = |href: String| -> Value {
            if let Some(auth) = auth_header {
                json!({ "href": href, "header": { "Authorization": auth } })
            } else {
                json!({ "href": href })
            }
        };

        if op == "upload" {
            if exists {
                // Per Git LFS spec: omit actions when server already holds the object.
                out_objs.push(json!({ "oid": oid, "size": size }));
            } else {
                out_objs.push(json!({
                    "oid": oid,
                    "size": size,
                    "authenticated": true,
                    "actions": {
                        "upload": make_action(format!("{base_lfs}/objects/{oid}")),
                        "verify": make_action(format!("{base_lfs}/verify"))
                    }
                }));
            }
        } else if exists {
            out_objs.push(json!({
                "oid": oid,
                "size": size,
                "authenticated": true,
                "actions": {
                    "download": make_action(format!("{base_lfs}/objects/{oid}"))
                }
            }));
        } else {
            out_objs.push(json!({
                "oid": oid,
                "size": size,
                "error": { "code": 404, "message": "Object does not exist" }
            }));
        }
    }

    Ok(json_resp(
        200,
        &json!({
            "transfer": "basic",
            "objects": out_objs
        }),
    ))
}

fn handle_put_object(
    repo: &Repository,
    req: &HttpRequest,
    oid: &str,
) -> Result<HttpResponse, ServerError> {
    let actual = hex_lower(&Sha256::digest(&req.body));
    if actual != oid {
        return Ok(json_resp(
            422,
            &json!({
                "message": format!("SHA-256 mismatch: expected {oid}, got {actual}")
            }),
        ));
    }
    let dst = lfs_object_path(repo, oid)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if !dst.is_file() {
        static LFS_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = LFS_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = dst.file_name().and_then(|n| n.to_str()).unwrap_or("lfs");
        let tmp = dst.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
        if let Err(e) = fs::write(&tmp, &req.body) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        if dst.is_file() {
            let _ = fs::remove_file(&tmp);
        } else if let Err(e) = fs::rename(&tmp, &dst) {
            let _ = fs::remove_file(&tmp);
            if !dst.is_file() {
                return Err(e.into());
            }
        }
    }
    Ok(HttpResponse {
        status: 200,
        content_type: "application/octet-stream".into(),
        body: Vec::new(),
        www_authenticate: None,
        extra_headers: Vec::new(),
    })
}

fn handle_get_object(repo: &Repository, oid: &str) -> Result<HttpResponse, ServerError> {
    let path = lfs_object_path(repo, oid)?;
    if !path.is_file() {
        return Ok(json_resp(404, &json!({ "message": "Object not found" })));
    }
    let bytes = fs::read(&path)?;
    Ok(HttpResponse {
        status: 200,
        content_type: "application/octet-stream".into(),
        body: bytes,
        www_authenticate: None,
        extra_headers: Vec::new(),
    })
}

fn handle_verify(repo: &Repository, req: &HttpRequest) -> Result<HttpResponse, ServerError> {
    let v: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            return Ok(json_resp(
                422,
                &json!({ "message": format!("invalid verify JSON: {e}") }),
            ));
        }
    };
    let Some(oid) = v.get("oid").and_then(Value::as_str) else {
        return Ok(json_resp(422, &json!({ "message": "missing oid" })));
    };
    let Some(size) = v.get("size").and_then(Value::as_u64) else {
        return Ok(json_resp(422, &json!({ "message": "missing size" })));
    };
    if !is_valid_oid(oid) {
        return Ok(json_resp(422, &json!({ "message": "invalid oid" })));
    }
    let path = lfs_object_path(repo, oid)?;
    let Ok(meta) = fs::metadata(&path) else {
        return Ok(json_resp(404, &json!({ "message": "Object not found" })));
    };
    if meta.len() != size {
        return Ok(json_resp(
            422,
            &json!({ "message": "Object size mismatch" }),
        ));
    }
    Ok(HttpResponse {
        status: 200,
        content_type: LFS_MEDIA_TYPE.into(),
        body: Vec::new(),
        www_authenticate: None,
        extra_headers: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfs_put_16_threads_identical_oid_no_race_or_tmp_leak() {
        let dir =
            std::env::temp_dir().join(format!("arks-lfs-v160-concurrent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let payload = b"v1.6.0-lfs-concurrent-identical-object-payload".to_vec();
        let oid = hex_lower(&Sha256::digest(&payload));

        let mut handles = Vec::new();
        for _ in 0..16 {
            let gd = git_dir.clone();
            let o = oid.clone();
            let body = payload.clone();
            handles.push(std::thread::spawn(move || {
                let repo = Repository::open(&gd).unwrap();
                let req = HttpRequest {
                    method: "PUT".into(),
                    path: format!("/info/lfs/objects/{o}"),
                    query: String::new(),
                    body,
                    git_protocol: None,
                    authorization: None,
                    destination: None,
                    lock_token: None,
                    host: None,
                    cookie: None,
                    origin: None,
                    forwarded_proto: None,
                    sec_fetch_site: None,
                    headers: Vec::new(),
                };
                let resp = handle_put_object(&repo, &req, &o).unwrap();
                assert_eq!(resp.status, 200);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let repo = Repository::open(&git_dir).unwrap();
        let obj_path = lfs_object_path(&repo, &oid).unwrap();
        assert_eq!(fs::read(&obj_path).unwrap(), payload);
        let leftovers: Vec<_> = fs::read_dir(obj_path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssh_lfs_bearer_registry_enforces_repo_op_and_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let repo_a = dir.path().join("repo-a.git");
        let repo_b = dir.path().join("repo-b.git");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        let dl_tok = format!("arks_lfs_unit_dl_{}", std::process::id());
        let ul_tok = format!("arks_lfs_unit_ul_{}", std::process::id());
        let exp_tok = format!("arks_lfs_unit_exp_{}", std::process::id());
        register_ssh_lfs_token_for_user(dl_tok.clone(), &repo_a, false, 60, Some("reader"));
        register_ssh_lfs_token_for_user(ul_tok.clone(), &repo_a, true, 60, Some("admin"));
        register_ssh_lfs_token(exp_tok.clone(), &repo_a, true, 0);

        let dl_hdr = format!("Bearer {dl_tok}");
        let ul_hdr = format!("Bearer {ul_tok}");
        let exp_hdr = format!("Bearer {exp_tok}");

        // Download token: allowed for read on repo_a, rejected for write and for repo_b.
        assert_eq!(
            verify_ssh_lfs_bearer(Some(&dl_hdr), &repo_a, false).as_deref(),
            Some("reader")
        );
        assert_eq!(verify_ssh_lfs_bearer(Some(&dl_hdr), &repo_a, true), None);
        assert_eq!(verify_ssh_lfs_bearer(Some(&dl_hdr), &repo_b, false), None);

        // Upload token: allowed for read and write on repo_a, rejected on repo_b.
        assert_eq!(
            verify_ssh_lfs_bearer(Some(&ul_hdr), &repo_a, false).as_deref(),
            Some("admin")
        );
        assert_eq!(
            verify_ssh_lfs_bearer(Some(&ul_hdr), &repo_a, true).as_deref(),
            Some("admin")
        );
        assert_eq!(verify_ssh_lfs_bearer(Some(&ul_hdr), &repo_b, true), None);

        // Zero-TTL token and bogus token rejected.
        assert_eq!(verify_ssh_lfs_bearer(Some(&exp_hdr), &repo_a, false), None);
        assert_eq!(
            verify_ssh_lfs_bearer(Some("Bearer arks_lfs_unknown"), &repo_a, false),
            None
        );
        assert_eq!(
            verify_ssh_lfs_bearer(Some("Basic dXNlcjpwYXNz"), &repo_a, false),
            None
        );

        // Write-request classifier checks.
        let get_req = HttpRequest::new("GET", "/repo.git/info/lfs/objects/abc", "", Vec::new());
        assert!(!is_lfs_write_request(&get_req));
        let put_req = HttpRequest::new("PUT", "/repo.git/info/lfs/objects/abc", "", Vec::new());
        assert!(is_lfs_write_request(&put_req));
        let verify_req = HttpRequest::new("POST", "/repo.git/info/lfs/verify", "", Vec::new());
        assert!(is_lfs_write_request(&verify_req));
        let batch_dl = HttpRequest::new(
            "POST",
            "/repo.git/info/lfs/objects/batch",
            "",
            br#"{"operation":"download","objects":[]}"#.to_vec(),
        );
        assert!(!is_lfs_write_request(&batch_dl));
        let batch_ul = HttpRequest::new(
            "POST",
            "/repo.git/info/lfs/objects/batch",
            "",
            br#"{"operation":"upload","objects":[]}"#.to_vec(),
        );
        assert!(is_lfs_write_request(&batch_ul));
        let batch_bad = HttpRequest::new(
            "POST",
            "/repo.git/info/lfs/objects/batch",
            "",
            b"not-json".to_vec(),
        );
        assert!(is_lfs_write_request(&batch_bad));
    }
}
