//! Native Git LFS server endpoints for `arks serve` (`info/lfs`, E7).
//!
//! Primary references:
//! - <https://github.com/git-lfs/git-lfs/blob/main/docs/api/batch.md>
//! - <https://github.com/git-lfs/git-lfs/blob/main/docs/api/basic-transfers.md>
//!
//! Spec: `sot:root/v0-2-0-scope-expansion` §2.7 (E7).

use crate::error::ServerError;
use crate::http::{HttpRequest, HttpResponse};
use crate::lfs_s3::{S3PresignConfig, now_unix_secs, presign_s3_url};
use arks_repo::Repository;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

pub const LFS_MEDIA_TYPE: &str = "application/vnd.git-lfs+json";
/// Prefix for ephemeral Bearer tokens minted by SSH `git-lfs-authenticate`.
pub const SSH_LFS_TOKEN_PREFIX: &str = "arks_lfs_";
/// Fixed streaming chunk size per LFS upload/download transfer (64 KiB).
pub const LFS_STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// Default maximum single LFS object size (4 GiB; configurable via `ARKS_LFS_MAX_OBJECT_BYTES`).
pub const LFS_MAX_OBJECT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Upper bound on tracked in-memory SSH LFS tokens to prevent unbounded growth.
const MAX_SSH_LFS_TOKENS: usize = 4096;

/// Result of a streaming Git LFS object upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsStreamPutResult {
    pub oid: String,
    pub bytes_written: u64,
    pub already_existed: bool,
}

/// Active maximum single LFS object size (`ARKS_LFS_MAX_OBJECT_BYTES` override or 4 GiB default).
pub fn lfs_max_object_bytes() -> u64 {
    std::env::var("ARKS_LFS_MAX_OBJECT_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(LFS_MAX_OBJECT_BYTES)
}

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
    if map.len() >= MAX_SSH_LFS_TOKENS
        && !map.contains_key(&token)
        && let Some(evict_key) = map
            .iter()
            .min_by_key(|(_, v)| v.expires_at)
            .map(|(k, _)| k.clone())
    {
        map.remove(&evict_key);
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

/// The user of a request that has the header from `git-lfs-authenticate`, when the header is
/// good for the repository in `git_dir` and for what the request asks.
pub(crate) fn ssh_lfs_user(req: &HttpRequest, git_dir: &Path) -> Option<String> {
    if !takes_ssh_lfs_header(&req.path) {
        return None;
    }
    let auth = req.authorization.as_deref();
    if !auth.is_some_and(is_ssh_lfs_bearer_header) {
        return None;
    }
    // The header belongs to the common directory; a linked work tree has another `git_dir`.
    let common = Repository::open(git_dir).map(|r| r.common_dir().to_path_buf());
    let common = common.as_deref().unwrap_or(git_dir);
    verify_ssh_lfs_bearer(auth, common, is_lfs_write_request(req))
}

/// Whether a request to `path` may have the header from `git-lfs-authenticate`. The lock
/// requests ask for an account.
pub(crate) fn takes_ssh_lfs_header(path: &str) -> bool {
    is_lfs_path(path) && !path.contains("/info/lfs/locks")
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
        if let Ok(v) = serde_json::from_slice::<Value>(&req.body)
            && v.get("operation").and_then(Value::as_str) == Some("download")
        {
            return false;
        }
        return true;
    }
    true
}

/// Returns `true` when `oid` is a valid lowercase 64-character SHA-256 hex digest.
pub fn is_valid_oid(oid: &str) -> bool {
    oid.len() == 64 && oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn lfs_objects_dir(repo: &Repository) -> PathBuf {
    repo.common_dir().join("lfs").join("objects")
}

fn lfs_object_path(repo: &Repository, oid: &str) -> Result<PathBuf, ServerError> {
    if !is_valid_oid(oid) {
        return Err(ServerError::Protocol(format!("invalid LFS oid: {oid}")));
    }
    Ok(lfs_objects_dir(repo)
        .join(&oid[0..2])
        .join(&oid[2..4])
        .join(oid))
}

/// Return the on-disk byte size of a stored LFS object, or `Ok(None)` if absent.
pub fn lfs_object_size(repo: &Repository, oid: &str) -> Result<Option<u64>, ServerError> {
    let path = lfs_object_path(repo, oid)?;
    match fs::metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Stream an LFS object upload directly from `reader` to disk in fixed 64 KiB chunks,
/// verifying exact `content_length` and incremental SHA-256 against `oid` before
/// `sync_all()` and atomic rename. Deletes the temporary file on any error or mismatch.
pub fn stream_lfs_upload<R: Read>(
    repo: &Repository,
    oid: &str,
    content_length: u64,
    reader: &mut R,
) -> Result<LfsStreamPutResult, ServerError> {
    stream_lfs_upload_with_limit(repo, oid, content_length, lfs_max_object_bytes(), reader)
}

/// Like [`stream_lfs_upload`] with an explicit maximum byte cap.
pub fn stream_lfs_upload_with_limit<R: Read>(
    repo: &Repository,
    oid: &str,
    content_length: u64,
    max_bytes: u64,
    reader: &mut R,
) -> Result<LfsStreamPutResult, ServerError> {
    let dst = lfs_object_path(repo, oid)?;
    if content_length > max_bytes {
        return Err(ServerError::Protocol(format!(
            "LFS object size {content_length} exceeds limit {max_bytes}"
        )));
    }
    let objects_dir = lfs_objects_dir(repo);
    fs::create_dir_all(&objects_dir)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }

    static LFS_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = LFS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = objects_dir.join(format!(".tmp.{oid}.{}.{seq}", std::process::id()));
    let mut guard = TempFileGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; LFS_STREAM_CHUNK_BYTES];
    let mut bytes_written: u64 = 0;

    while bytes_written < content_length {
        let want = ((content_length - bytes_written) as usize).min(LFS_STREAM_CHUNK_BYTES);
        match reader.read(&mut chunk[..want]) {
            Ok(0) => {
                return Err(ServerError::Protocol(format!(
                    "unexpected EOF during LFS upload: expected {content_length} bytes, got {bytes_written}"
                )));
            }
            Ok(n) => {
                hasher.update(&chunk[..n]);
                file.write_all(&chunk[..n])?;
                bytes_written = bytes_written.saturating_add(n as u64);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }

    let actual = hex_lower(&hasher.finalize());
    if actual != oid {
        return Err(ServerError::Protocol(format!(
            "SHA-256 mismatch: expected {oid}, got {actual}"
        )));
    }
    file.sync_all()?;
    drop(file);

    if dst.is_file() {
        return Ok(LfsStreamPutResult {
            oid: oid.to_string(),
            bytes_written,
            already_existed: true,
        });
    }
    match fs::rename(&tmp_path, &dst) {
        Ok(()) => {
            guard.armed = false;
            Ok(LfsStreamPutResult {
                oid: oid.to_string(),
                bytes_written,
                already_existed: false,
            })
        }
        Err(_) if dst.is_file() => Ok(LfsStreamPutResult {
            oid: oid.to_string(),
            bytes_written,
            already_existed: true,
        }),
        Err(e) => Err(e.into()),
    }
}

/// Deterministic per-repository S3 object key (`repos/<16-hex-repo-hash>/objects/<aa>/<bb>/<oid>`)
/// derived from the canonicalized repository common directory so multiple repositories sharing
/// a bucket cannot read or overwrite each other's LFS objects.
pub fn lfs_object_key_for_repo(repo: &Repository, oid: &str) -> String {
    let canonical = canonical_repo_key(repo.common_dir());
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    let repo_hash = hex_lower(&digest[..8]);
    if oid.len() >= 4 {
        format!(
            "repos/{repo_hash}/objects/{}/{}/{oid}",
            &oid[0..2],
            &oid[2..4]
        )
    } else {
        format!("repos/{repo_hash}/objects/{oid}")
    }
}

/// Open a stored LFS object and return its open file handle together with the byte size
/// measured on that exact file descriptor, or `Ok(None)` if absent.
pub fn open_lfs_download(
    repo: &Repository,
    oid: &str,
) -> Result<Option<(fs::File, u64)>, ServerError> {
    let path = lfs_object_path(repo, oid)?;
    let file = match fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(None);
    }
    Ok(Some((file, meta.len())))
}

/// Stream exactly `expected_size` bytes from an already-open LFS file handle into `writer`
/// in fixed 64 KiB chunks using `Read::take(expected_size)`, verifying exact byte count.
pub fn stream_lfs_file<W: Write>(
    file: &mut fs::File,
    expected_size: u64,
    writer: &mut W,
) -> Result<u64, ServerError> {
    let mut limited = Read::take(file, expected_size);
    let mut chunk = vec![0u8; LFS_STREAM_CHUNK_BYTES];
    let mut written: u64 = 0;
    loop {
        match limited.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                writer.write_all(&chunk[..n])?;
                written = written.saturating_add(n as u64);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    if written != expected_size {
        return Err(ServerError::Io(format!(
            "LFS object size changed during download: expected {expected_size}, wrote {written}"
        )));
    }
    Ok(written)
}

/// Stream a stored LFS object directly from disk into `writer` in fixed 64 KiB chunks
/// without loading the whole file into memory.
pub fn stream_lfs_download<W: Write>(
    repo: &Repository,
    oid: &str,
    writer: &mut W,
) -> Result<u64, ServerError> {
    let Some((mut file, expected_size)) = open_lfs_download(repo, oid)? else {
        return Err(ServerError::Io(format!("NotFound: LFS object {oid}")));
    };
    stream_lfs_file(&mut file, expected_size, writer)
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
        let host = req.host.as_deref().unwrap_or("127.0.0.1");
        let base_lfs = format!("{scheme}://{host}{repo_prefix}/info/lfs");
        let env_s3 = S3PresignConfig::from_env();
        return handle_lfs_batch_with_s3(repo, req, &base_lfs, env_s3.as_ref());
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
            "GET" | "HEAD" => handle_get_object(repo, oid),
            _ => Ok(json_resp(405, &json!({ "message": "method not allowed" }))),
        };
    }

    Ok(json_resp(
        404,
        &json!({ "message": "unknown LFS endpoint" }),
    ))
}

/// Handle `POST .../info/lfs/objects/batch`, emitting direct AWS SigV4 presigned S3
/// transfer URLs when `s3_cfg` is provided or backward-compatible local URLs when `None`.
pub fn handle_lfs_batch_with_s3(
    repo: &Repository,
    req: &HttpRequest,
    base_url: &str,
    s3_cfg: Option<&S3PresignConfig>,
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

    let trimmed_base = base_url.trim_end_matches('/');
    let base_lfs = if trimmed_base.ends_with("/info/lfs") {
        trimmed_base.to_string()
    } else {
        format!("{trimmed_base}/info/lfs")
    };
    let auth_header = req.authorization.as_deref();
    let max_bytes = lfs_max_object_bytes();
    let now_ts = now_unix_secs();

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
        if size > max_bytes {
            out_objs.push(json!({
                "oid": oid,
                "size": size,
                "error": { "code": 413, "message": "Object exceeds maximum allowed size" }
            }));
            continue;
        }

        if let Some(cfg) = s3_cfg {
            let method = if op == "upload" { "PUT" } else { "GET" };
            let key = lfs_object_key_for_repo(repo, oid);
            let presigned = match presign_s3_url(cfg, method, &key, now_ts) {
                Ok(act) => act,
                Err(msg) => {
                    return Ok(json_resp(
                        500,
                        &json!({ "message": format!("S3 presign error: {msg}") }),
                    ));
                }
            };
            let mut hdr_map = Map::new();
            for (k, val) in presigned.headers {
                hdr_map.insert(k, Value::String(val));
            }
            let action_val = json!({
                "href": presigned.href,
                "expires_in": presigned.expires_in,
                "header": Value::Object(hdr_map),
            });
            let actions = if op == "upload" {
                json!({ "upload": action_val })
            } else {
                json!({ "download": action_val })
            };
            out_objs.push(json!({
                "oid": oid,
                "size": size,
                "authenticated": true,
                "actions": actions,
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
    let mut cursor = Cursor::new(req.body.as_slice());
    match stream_lfs_upload(repo, oid, req.body.len() as u64, &mut cursor) {
        Ok(_) => Ok(HttpResponse {
            status: 200,
            content_type: "application/octet-stream".into(),
            body: Vec::new(),
            www_authenticate: None,
            extra_headers: Vec::new(),
        }),
        Err(ServerError::Protocol(msg)) if msg.contains("exceeds limit") => {
            Ok(json_resp(413, &json!({ "message": msg })))
        }
        Err(ServerError::Protocol(msg)) => Ok(json_resp(422, &json!({ "message": msg }))),
        Err(e) => Err(e),
    }
}

fn handle_get_object(repo: &Repository, oid: &str) -> Result<HttpResponse, ServerError> {
    let Some((mut file, size)) = open_lfs_download(repo, oid)? else {
        return Ok(json_resp(404, &json!({ "message": "Object not found" })));
    };
    let mut out = Vec::with_capacity((size as usize).min(LFS_STREAM_CHUNK_BYTES));
    stream_lfs_file(&mut file, size, &mut out)?;
    Ok(HttpResponse {
        status: 200,
        content_type: "application/octet-stream".into(),
        body: out,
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
    let Some(actual_size) = lfs_object_size(repo, oid)? else {
        return Ok(json_resp(404, &json!({ "message": "Object not found" })));
    };
    if actual_size != size {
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

    fn open_test_repo(dir: &Path) -> Repository {
        fs::create_dir_all(dir.join("objects")).unwrap();
        fs::create_dir_all(dir.join("refs/heads")).unwrap();
        fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        Repository::open(dir).unwrap()
    }

    #[test]
    fn stream_lfs_upload_and_download_multi_chunk_and_cleanup_on_errors() {
        let dir = tempfile::tempdir().unwrap();
        let repo = open_test_repo(dir.path());
        let payload: Vec<u8> = (0..(LFS_STREAM_CHUNK_BYTES * 4 + 137))
            .map(|i| (i.wrapping_mul(31) & 0xff) as u8)
            .collect();
        let oid = hex_lower(&Sha256::digest(&payload));

        let mut reader = Cursor::new(payload.as_slice());
        let first = stream_lfs_upload(&repo, &oid, payload.len() as u64, &mut reader).unwrap();
        assert_eq!(first.oid, oid);
        assert_eq!(first.bytes_written, payload.len() as u64);
        assert!(!first.already_existed);
        assert_eq!(
            lfs_object_size(&repo, &oid).unwrap(),
            Some(payload.len() as u64)
        );

        // Duplicate identical upload reports already_existed without corrupting object or leaking temps.
        let mut reader2 = Cursor::new(payload.as_slice());
        let second = stream_lfs_upload(&repo, &oid, payload.len() as u64, &mut reader2).unwrap();
        assert!(second.already_existed);

        // Streaming download matches exact payload without whole-file fs::read.
        let mut downloaded = Vec::new();
        let dl_bytes = stream_lfs_download(&repo, &oid, &mut downloaded).unwrap();
        assert_eq!(dl_bytes, payload.len() as u64);
        assert_eq!(downloaded, payload);

        // Error paths: mismatch, premature EOF, size cap, and missing download.
        let wrong_oid = "b".repeat(64);
        let mut bad_hash = Cursor::new(b"wrong-content".as_slice());
        assert!(stream_lfs_upload(&repo, &wrong_oid, 13, &mut bad_hash).is_err());

        let mut short_reader = Cursor::new(b"short".as_slice());
        assert!(stream_lfs_upload(&repo, &wrong_oid, 100, &mut short_reader).is_err());

        let mut over_cap = Cursor::new(b"12345".as_slice());
        assert!(stream_lfs_upload_with_limit(&repo, &wrong_oid, 5, 4, &mut over_cap).is_err());

        let mut missing_out = Vec::new();
        assert!(stream_lfs_download(&repo, &wrong_oid, &mut missing_out).is_err());

        // Zero leftover .tmp.* files in <lfs_objects_dir>.
        let leftovers: Vec<_> = fs::read_dir(lfs_objects_dir(&repo))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[test]
    fn lfs_batch_with_s3_presigned_urls_and_local_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let repo = open_test_repo(dir.path());
        let oid = "a".repeat(64);
        let s3 = S3PresignConfig {
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: "lfs-bucket".into(),
            region: "us-east-1".into(),
            access_key_id: "TESTLFSKEY".into(),
            secret_access_key: "test-lfs-secret".into(),
            session_token: None,
            key_prefix: "repo1".into(),
            expires_secs: 600,
            path_style: true,
        };

        for (op, expected_method) in [("upload", "PUT"), ("download", "GET")] {
            let body = json!({ "operation": op, "objects": [{ "oid": oid, "size": 128 }] })
                .to_string()
                .into_bytes();
            let req = HttpRequest::new("POST", "/info/lfs/objects/batch", "", body);
            let resp =
                handle_lfs_batch_with_s3(&repo, &req, "http://127.0.0.1:8080/info/lfs", Some(&s3))
                    .unwrap();
            assert_eq!(resp.status, 200);
            let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
            let act = &parsed["objects"][0]["actions"][op];
            let href = act["href"].as_str().unwrap();
            assert_eq!(act["expires_in"].as_u64(), Some(600));
            assert!(act["header"].is_object());
            let rest = href.strip_prefix("http://").unwrap();
            let (host, after) = rest.split_once('/').unwrap();
            let (tail, query) = after.split_once('?').unwrap();
            crate::lfs_s3::verify_presigned_s3_query(
                &s3,
                expected_method,
                &format!("/{tail}"),
                query,
                host,
                now_unix_secs(),
            )
            .unwrap();
        }

        // Unconfigured S3 (None) stays 100% backward-compatible with local server batch URLs.
        let body = json!({ "operation": "upload", "objects": [{ "oid": oid, "size": 128 }] })
            .to_string()
            .into_bytes();
        let req = HttpRequest::new("POST", "/info/lfs/objects/batch", "", body);
        let local_resp =
            handle_lfs_batch_with_s3(&repo, &req, "http://127.0.0.1:8080/info/lfs", None).unwrap();
        assert_eq!(local_resp.status, 200);
        let parsed: Value = serde_json::from_slice(&local_resp.body).unwrap();
        assert_eq!(
            parsed["objects"][0]["actions"]["upload"]["href"].as_str(),
            Some(format!("http://127.0.0.1:8080/info/lfs/objects/{oid}").as_str())
        );
        assert_eq!(
            parsed["objects"][0]["actions"]["verify"]["href"].as_str(),
            Some("http://127.0.0.1:8080/info/lfs/verify")
        );
    }

    #[test]
    fn s3_presigned_lfs_keys_isolate_distinct_repositories() {
        let dir = tempfile::tempdir().unwrap();
        let dir_a = dir.path().join("alpha.git");
        let dir_b = dir.path().join("beta.git");
        let repo_a = open_test_repo(&dir_a);
        let repo_b = open_test_repo(&dir_b);
        let repo_a_reopened = Repository::open(&dir_a).unwrap();

        let oid = "c".repeat(64);
        let key_a = lfs_object_key_for_repo(&repo_a, &oid);
        let key_a2 = lfs_object_key_for_repo(&repo_a_reopened, &oid);
        let key_b = lfs_object_key_for_repo(&repo_b, &oid);

        assert_eq!(key_a, key_a2);
        assert_ne!(
            key_a, key_b,
            "distinct repos must not share the same S3 object key"
        );
        for key in [&key_a, &key_b] {
            assert!(key.starts_with("repos/"), "unexpected key prefix: {key}");
            assert!(
                key.ends_with(&format!("/objects/cc/cc/{oid}")),
                "unexpected key suffix: {key}"
            );
            let hash_part = key
                .strip_prefix("repos/")
                .unwrap()
                .split('/')
                .next()
                .unwrap();
            assert_eq!(hash_part.len(), 16);
            assert!(
                hash_part
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            );
        }

        let s3 = S3PresignConfig {
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: "shared-lfs-bucket".into(),
            region: "us-east-1".into(),
            access_key_id: "TESTKEYISO".into(),
            secret_access_key: "test-secret-iso".into(),
            session_token: None,
            key_prefix: "tenant".into(),
            expires_secs: 300,
            path_style: true,
        };
        for op in ["upload", "download"] {
            let body = json!({ "operation": op, "objects": [{ "oid": oid, "size": 64 }] })
                .to_string()
                .into_bytes();
            let req = HttpRequest::new("POST", "/info/lfs/objects/batch", "", body);
            let resp_a = handle_lfs_batch_with_s3(
                &repo_a,
                &req,
                "http://127.0.0.1:8080/info/lfs",
                Some(&s3),
            )
            .unwrap();
            let resp_b = handle_lfs_batch_with_s3(
                &repo_b,
                &req,
                "http://127.0.0.1:8080/info/lfs",
                Some(&s3),
            )
            .unwrap();
            let va: Value = serde_json::from_slice(&resp_a.body).unwrap();
            let vb: Value = serde_json::from_slice(&resp_b.body).unwrap();
            let href_a = va["objects"][0]["actions"][op]["href"].as_str().unwrap();
            let href_b = vb["objects"][0]["actions"][op]["href"].as_str().unwrap();
            let path_a = href_a.split('?').next().unwrap();
            let path_b = href_b.split('?').next().unwrap();
            assert_ne!(path_a, path_b);
            assert!(path_a.contains(&key_a));
            assert!(path_b.contains(&key_b));
        }
    }

    #[test]
    fn open_lfs_download_and_stream_lfs_file_enforce_exact_size() {
        let dir = tempfile::tempdir().unwrap();
        let repo = open_test_repo(dir.path());
        let payload = b"single-fd-zero-toctou-lfs-payload-bytes".to_vec();
        let oid = hex_lower(&Sha256::digest(&payload));

        assert!(open_lfs_download(&repo, &oid).unwrap().is_none());

        let mut reader = Cursor::new(payload.as_slice());
        stream_lfs_upload(&repo, &oid, payload.len() as u64, &mut reader).unwrap();

        let (mut file, size) = open_lfs_download(&repo, &oid).unwrap().unwrap();
        assert_eq!(size, payload.len() as u64);
        let mut out = Vec::new();
        let written = stream_lfs_file(&mut file, size, &mut out).unwrap();
        assert_eq!(written, size);
        assert_eq!(out, payload);

        // Truncation (expected_size > remaining bytes) must error.
        let (mut file_short, _) = open_lfs_download(&repo, &oid).unwrap().unwrap();
        let mut short_out = Vec::new();
        assert!(stream_lfs_file(&mut file_short, size + 10, &mut short_out).is_err());

        // Read::take caps output strictly to expected_size even if file grew.
        let (mut file_cap, _) = open_lfs_download(&repo, &oid).unwrap().unwrap();
        let mut cap_out = Vec::new();
        let capped = stream_lfs_file(&mut file_cap, 10, &mut cap_out).unwrap();
        assert_eq!(capped, 10);
        assert_eq!(cap_out, &payload[..10]);
    }
}
