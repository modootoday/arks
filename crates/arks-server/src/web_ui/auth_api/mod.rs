//! Self-hosted multi-user auth, session cookies, RBAC, self-service SSH keys & PATs,
//! RFC 8628 self-hosted OAuth Device Flow, and unified `/api/v1/*` JSON REST API
//! sharing the single atomic `ForgeStore`.

mod accounts;
#[cfg(test)]
mod tests;
mod unified_api;

#[cfg(test)]
use accounts::pat_access_allowed;
pub use accounts::{
    handle_add_ssh_key, handle_create_token, handle_delete_ssh_key, handle_device_approve,
    handle_device_code, handle_device_token, handle_login, handle_logout, handle_register,
    handle_revoke_token, render_device_approve, render_login, render_register, render_ssh_keys,
    render_tokens, ssh_key_fingerprint, validate_openssh_public_key,
};
pub(crate) use accounts::{
    is_login_rate_limited, is_login_rate_limited_for, record_login_failure,
    record_login_failure_for, sync_authorized_keys,
};
pub use unified_api::handle_unified_api;

use super::WEB_UI_CSP;
use super::store::{ForgeStore, PatRecord, SessionRecord, now_unix, parse_form_urlencoded};
use crate::http::{HttpRequest, HttpResponse};
use crate::web::core::ctx::{SessionCtx, UserRole};
use sha2::{Digest, Sha256};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use subtle::ConstantTimeEq;

static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

const PBKDF2_ITERS: u32 = 600_000;
const MIN_PASSWORD_LEN: usize = 8;
pub(crate) const SESSION_IDLE_SECS: i64 = 12 * 3600;
pub(crate) const SESSION_ABS_SECS: i64 = 7 * 86_400;
pub(crate) const VALID_PAT_SCOPES: &[&str] = &[
    "repo:read",
    "repo:write",
    "admin",
    "webhooks",
    "kinetic:write",
];

fn sha256_hex(input: &[u8]) -> String {
    hex_encode(&Sha256::digest(input))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        let byte = u8::from_str_radix(&s[i..i + 2], 16).ok()?;
        out.push(byte);
    }
    Some(out)
}

/// Fill a vector with cryptographically secure random bytes from the OS CSPRNG (`ring`).
pub(crate) fn csprng_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    // arks uses rustls's ring provider intentionally for zero-CMake/NASM 8-target portability.
    #[allow(deprecated)]
    let ring = rustls::crypto::ring::default_provider();
    if ring.secure_random.fill(&mut buf).is_err() {
        // Defensive fallback only if ring RNG fails unexpectedly.
        let seq = NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
        let seed = format!("fallback:{}:{}:{}", now_unix(), std::process::id(), seq);
        let digest = Sha256::digest(seed.as_bytes());
        for (i, b) in buf.iter_mut().enumerate() {
            *b = digest[i % digest.len()];
        }
    }
    buf
}

pub(crate) fn generate_token(prefix: &str) -> String {
    let raw = csprng_bytes(24); // 192 bits of OS CSPRNG entropy
    format!("{prefix}{}", hex_encode(&raw))
}

/// RFC 2898 PBKDF2-HMAC-SHA256 (32-byte derived key) backed by `ring::pbkdf2`.
pub(crate) fn pbkdf2_hmac_sha256_32(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut dk = [0u8; 32];
    let iters = NonZeroU32::new(iterations.max(1)).expect("non-zero iterations");
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        iters,
        salt,
        password,
        &mut dk,
    );
    dk
}

pub(crate) fn password_needs_rehash(stored: &str) -> bool {
    !stored.starts_with(&format!("pbkdf2_sha256${PBKDF2_ITERS}$"))
}

pub(crate) fn hash_user_password(_username: &str, password: &str) -> String {
    let salt = csprng_bytes(16);
    let dk = pbkdf2_hmac_sha256_32(password.as_bytes(), &salt, PBKDF2_ITERS);
    format!(
        "pbkdf2_sha256${}${}${}",
        PBKDF2_ITERS,
        hex_encode(&salt),
        hex_encode(&dk)
    )
}

/// Verify a password against either PBKDF2-HMAC-SHA256 or legacy `arks-pw-v1` hashes in constant time.
pub(crate) fn verify_user_password(username: &str, password: &str, stored: &str) -> bool {
    if let Some(rest) = stored.strip_prefix("pbkdf2_sha256$") {
        let mut parts = rest.split('$');
        let Some(iters_str) = parts.next() else {
            return false;
        };
        let Some(salt_hex) = parts.next() else {
            return false;
        };
        let Some(dk_hex) = parts.next() else {
            return false;
        };
        let Ok(iters) = iters_str.parse::<u32>() else {
            return false;
        };
        if iters == 0 || iters > 2_000_000 {
            return false;
        }
        let (Some(salt), Some(expected_dk)) = (hex_decode(salt_hex), hex_decode(dk_hex)) else {
            return false;
        };
        if expected_dk.len() != 32 {
            return false;
        }
        let actual = pbkdf2_hmac_sha256_32(password.as_bytes(), &salt, iters);
        return bool::from(actual.ct_eq(expected_dk.as_slice()));
    }
    let legacy = sha256_hex(format!("arks-pw-v1:{username}:{password}").as_bytes());
    legacy.len() == stored.len() && bool::from(legacy.as_bytes().ct_eq(stored.as_bytes()))
}

/// Hash a raw session cookie token for at-rest storage in `ForgeStore`.
pub(crate) fn hash_session_token(raw: &str) -> String {
    format!("sha256:{}", sha256_hex(raw.as_bytes()))
}

/// Constant-time match for a stored session token (hashed `sha256:...` or legacy raw).
pub(crate) fn session_token_matches(stored: &str, raw: &str) -> bool {
    if let Some(expected_hex) = stored.strip_prefix("sha256:") {
        let actual_hex = sha256_hex(raw.as_bytes());
        ct_str_eq(expected_hex, &actual_hex)
    } else {
        ct_str_eq(stored, raw)
    }
}

/// Check both absolute (`expires_at`) and 12-hour idle (`last_seen_at`) session limits.
pub(crate) fn session_is_active(s: &SessionRecord, now: i64) -> bool {
    s.expires_at > now && (s.last_seen_at == 0 || now - s.last_seen_at <= SESSION_IDLE_SECS)
}

/// Extract the session token value from either `__Host-arks_session=` or `arks_session=`.
pub(crate) fn extract_session_cookie_value(cookie_hdr: &str) -> Option<&str> {
    for part in cookie_hdr.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed
            .strip_prefix("__Host-arks_session=")
            .or_else(|| trimmed.strip_prefix("arks_session="))
            && !val.is_empty()
        {
            return Some(val);
        }
    }
    None
}

pub(crate) fn session_cookie_header(tok: &str, req: &HttpRequest, clear: bool) -> String {
    let https = req.is_https();
    let name = if https {
        "__Host-arks_session"
    } else {
        "arks_session"
    };
    let secure = if https { "; Secure" } else { "" };
    if clear {
        format!("{name}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{secure}")
    } else {
        format!("{name}={tok}; HttpOnly; SameSite=Lax; Path=/{secure}")
    }
}

/// Sanitize client IP and User-Agent for single-line audit trail entries.
pub(crate) fn audit_req_meta(req: &HttpRequest) -> String {
    let ip = sanitize_single_line_label(req.client_ip().unwrap_or(""));
    let ua = req
        .header("user-agent")
        .map(sanitize_single_line_label)
        .unwrap_or_default();
    let ua_short: String = ua.chars().take(120).collect();
    format!("ip={ip} ua={ua_short}")
}

/// RFC 6750 Bearer error response with `WWW-Authenticate: Bearer ...` and RFC 9457 body.
pub fn bearer_error_response(
    status: u16,
    error: &str,
    scope: Option<&str>,
    detail: &str,
) -> HttpResponse {
    let mut challenge = format!("Bearer realm=\"arks\", error=\"{error}\"");
    if let Some(sc) = scope {
        challenge.push_str(&format!(", scope=\"{sc}\""));
    }
    let mut resp = if status == 403 {
        crate::web::api::problem::forbidden("", detail)
    } else {
        crate::web::api::problem::unauthorized("", detail)
    };
    resp.www_authenticate = Some(challenge);
    resp
}

pub fn json_response(status: u16, value: &serde_json::Value) -> HttpResponse {
    HttpResponse {
        status,
        content_type: "application/json; charset=utf-8".into(),
        body: serde_json::to_vec_pretty(value).unwrap_or_else(|_| b"{}".to_vec()),
        www_authenticate: None,
        extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
    }
}

pub fn json_serialize_response<T: serde::Serialize + ?Sized>(
    status: u16,
    value: &T,
) -> HttpResponse {
    HttpResponse {
        status,
        content_type: "application/json; charset=utf-8".into(),
        body: serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec()),
        www_authenticate: None,
        extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
    }
}

/// Decode standard Base64 (RFC 4648) for `Authorization: Basic ...` parsing.
fn decode_base64_basic(input: &str) -> Option<String> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    String::from_utf8(out).ok()
}

pub(crate) fn corrupt_store_response() -> HttpResponse {
    HttpResponse {
        status: 503,
        content_type: "text/plain; charset=utf-8".into(),
        body: b"Service Unavailable: forge store.json is corrupted (fail-closed).\n".to_vec(),
        www_authenticate: None,
        extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
    }
}

pub(crate) fn corrupt_store_json_response() -> HttpResponse {
    json_response(
        503,
        &serde_json::json!({"ok": false, "error": "forge store.json is corrupted (fail-closed)"}),
    )
}

/// Build a [`crate::push_policy::Pusher`] carrying the authenticated HTTP user (if any).
pub(crate) fn pusher_from_http(
    store: &ForgeStore,
    req: &HttpRequest,
) -> crate::push_policy::Pusher {
    let verified_user = resolve_actor(store, req).map(|(u, _)| u);
    crate::push_policy::Pusher {
        transport: "http",
        verified_user,
        authorization: req.authorization.clone(),
    }
}

/// Find a matching non-expired PAT for the request's `Authorization` header (Bearer/token or Basic PAT).
pub(crate) fn find_matching_pat<'a>(
    store: &'a ForgeStore,
    req: &HttpRequest,
    now: i64,
) -> Option<&'a PatRecord> {
    let auth = req.authorization.as_deref()?;
    if let Some(tok) = auth
        .strip_prefix("Bearer ")
        .or_else(|| auth.strip_prefix("token "))
    {
        let h = sha256_hex(tok.trim().as_bytes());
        return store
            .pats
            .iter()
            .find(|p| ct_str_eq(&p.token_hash, &h) && !p.is_expired(now));
    }
    if let Some(b64) = auth.strip_prefix("Basic ")
        && let Some(decoded) = decode_base64_basic(b64.trim())
        && let Some((user, secret)) = decoded.split_once(':')
    {
        let secret_hash = sha256_hex(secret.as_bytes());
        return store.pats.iter().find(|p| {
            ct_str_eq(&p.token_hash, &secret_hash)
                && !p.is_expired(now)
                && (user.is_empty() || p.username == user)
        });
    }
    None
}

/// Enforce that an explicit PAT carries `required_scope` (RFC 6750 §3.1 `insufficient_scope`).
pub fn enforce_pat_scope(
    store: &ForgeStore,
    req: &HttpRequest,
    required_scope: &str,
) -> Result<(), HttpResponse> {
    let now = now_unix();
    if let Some(pat) = find_matching_pat(store, req, now)
        && !pat.has_scope(required_scope)
    {
        return Err(bearer_error_response(
            403,
            "insufficient_scope",
            Some(required_scope),
            &format!("Token is missing required scope `{required_scope}`."),
        ));
    }
    Ok(())
}

/// Resolve the authenticated `(username, role)` from `Authorization: Bearer ...`,
/// `Authorization: Basic ...` (user:password or user:pat), or `Cookie: __Host-arks_session=...` / `arks_session=...`.
pub fn resolve_actor(store: &ForgeStore, req: &HttpRequest) -> Option<(String, String)> {
    if store.corrupt {
        return None;
    }
    let now = now_unix();
    if let Some(ref auth) = req.authorization {
        if let Some(tok) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("token "))
        {
            let h = sha256_hex(tok.trim().as_bytes());
            if let Some(pat) = store
                .pats
                .iter()
                .find(|p| ct_str_eq(&p.token_hash, &h) && !p.is_expired(now))
            {
                let role = store
                    .users
                    .iter()
                    .find(|u| u.username == pat.username)
                    .map(|u| u.role.clone())
                    .unwrap_or_else(|| "maintainer".into());
                return Some((pat.username.clone(), role));
            }
        }
        if let Some(b64) = auth.strip_prefix("Basic ")
            && let Some(decoded) = decode_base64_basic(b64.trim())
            && let Some((user, secret)) = decoded.split_once(':')
        {
            // 1. Check PAT as Basic password (`git clone http://user:arks_pat_...@host/...`).
            let secret_hash = sha256_hex(secret.as_bytes());
            if let Some(pat) = store.pats.iter().find(|p| {
                ct_str_eq(&p.token_hash, &secret_hash)
                    && !p.is_expired(now)
                    && (user.is_empty() || p.username == user)
            }) {
                let role = store
                    .users
                    .iter()
                    .find(|u| u.username == pat.username)
                    .map(|u| u.role.clone())
                    .unwrap_or_else(|| "maintainer".into());
                return Some((pat.username.clone(), role));
            }
            // 2. Check salted user password (PBKDF2-HMAC-SHA256 or legacy),
            //    enforcing per-(client IP, username) failed-auth rate limiting.
            //    Accounts with two-factor authentication enabled must use a PAT.
            let client_ip = req.client_ip().unwrap_or("");
            if !is_login_rate_limited_for(client_ip, user) {
                if let Some(acct) = store
                    .users
                    .iter()
                    .find(|u| u.username == user && u.totp_secret_b32.is_none())
                    && verify_user_password(&acct.username, secret, &acct.password_hash)
                {
                    return Some((acct.username.clone(), acct.role.clone()));
                }
                if !user.is_empty() {
                    record_login_failure_for(client_ip, user);
                }
            }
        }
        // Never fall back to cookie sessions when an explicit Authorization header failed.
        return None;
    }
    if let Some(ref cookie_hdr) = req.cookie
        && let Some(val) = extract_session_cookie_value(cookie_hdr)
        && let Some(sess) = store
            .sessions
            .iter()
            .find(|s| session_token_matches(&s.token, val) && session_is_active(s, now))
    {
        let role = store
            .users
            .iter()
            .find(|u| u.username == sess.username)
            .map(|u| u.role.clone())
            .unwrap_or_else(|| "maintainer".into());
        return Some((sess.username.clone(), role));
    }
    None
}

/// Constant-time string equality for secrets (PAT hashes, session tokens, CSRF tokens, 2FA recovery codes).
pub(crate) fn ct_str_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

/// Resolve active session `(username, csrf_token)` for Web UI header & form `_csrf` decoration.
pub fn resolve_session_with_csrf(
    store: &ForgeStore,
    req: &HttpRequest,
) -> Option<(String, String)> {
    if store.corrupt {
        return None;
    }
    let now = now_unix();
    let cookie_hdr = req.cookie.as_deref()?;
    let val = extract_session_cookie_value(cookie_hdr)?;
    if let Some(sess) = store
        .sessions
        .iter()
        .find(|s| session_token_matches(&s.token, val) && session_is_active(s, now))
    {
        return Some((sess.username.clone(), sess.csrf_token.clone()));
    }
    None
}

/// Resolve the active browser session into a typed [`SessionCtx`] (username, role, CSRF token).
pub fn resolve_session_ctx(store: &ForgeStore, req: &HttpRequest) -> Option<SessionCtx> {
    let (username, csrf_token) = resolve_session_with_csrf(store, req)?;
    let role = store
        .users
        .iter()
        .find(|u| u.username == username)
        .map(|u| UserRole::parse(&u.role))
        .unwrap_or(UserRole::Viewer);
    Some(SessionCtx {
        username,
        role,
        csrf_token,
    })
}

/// Unified Git Smart HTTP authentication against `ForgeStore` users/PATs.
/// A request for LFS objects may have the header from `git-lfs-authenticate` instead.
/// When zero users exist, loopback access stays open; once users exist, `git-receive-pack`
/// requires an `admin` or `maintainer` credential (Basic password, Basic PAT, or Bearer PAT).
pub fn check_git_http_auth(
    git_dir: &std::path::Path,
    req: &HttpRequest,
    is_write: bool,
) -> Result<(), HttpResponse> {
    let store = ForgeStore::load_shared(git_dir);
    if store.corrupt {
        return Err(corrupt_store_response());
    }
    if is_write && store.archived {
        return Err(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Forbidden: repository is archived (read-only).\n".to_vec(),
            www_authenticate: None,
            extra_headers: Vec::new(),
        });
    }
    let auth = req.authorization.as_deref();
    if crate::lfs_ssh::takes_ssh_lfs_header(&req.path)
        && auth.is_some_and(crate::lfs_ssh::is_ssh_lfs_bearer_header)
    {
        return match crate::lfs_ssh::ssh_lfs_user(req, git_dir) {
            Some(_) => Ok(()),
            None => Err(HttpResponse {
                status: 401,
                content_type: "text/plain".into(),
                body: b"unauthorized\n".to_vec(),
                www_authenticate: Some("Bearer realm=\"arks\"".into()),
                extra_headers: Vec::new(),
            }),
        };
    }
    let is_private = store.is_private();
    if store.users.is_empty() || (!is_write && !is_private) {
        return Ok(());
    }
    match resolve_actor(&store, req) {
        Some((_, role)) if !is_write || role == "admin" || role == "maintainer" => Ok(()),
        Some((_, role)) => Err(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: format!("Forbidden: role '{role}' cannot push to this repository.\n")
                .into_bytes(),
            www_authenticate: None,
            extra_headers: Vec::new(),
        }),
        None => Err(HttpResponse {
            status: 401,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Authentication required. Use a personal access token as the password \
                    (required when two-factor authentication is enabled).\n"
                .to_vec(),
            www_authenticate: Some("Basic realm=\"arks\"".into()),
            extra_headers: Vec::new(),
        }),
    }
}

/// Return `true` when operator explicitly disables public self-registration via `ARKS_DISABLE_REGISTRATION`.
pub(super) fn registration_disabled() -> bool {
    std::env::var("ARKS_DISABLE_REGISTRATION")
        .ok()
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

/// Default role for newly registered non-bootstrap accounts (`ARKS_DEFAULT_REGISTER_ROLE`: `"reader"` or `"maintainer"`).
pub(super) fn default_registration_role() -> &'static str {
    match std::env::var("ARKS_DEFAULT_REGISTER_ROLE")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some(v) if v.eq_ignore_ascii_case("reader") => "reader",
        _ => "maintainer",
    }
}

fn extract_origin_host(origin: &str) -> &str {
    origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .unwrap_or(origin)
        .split('/')
        .next()
        .unwrap_or("")
}

pub(crate) fn has_matching_same_origin(req: &HttpRequest) -> bool {
    match (req.origin.as_deref(), req.host.as_deref()) {
        (Some(origin), Some(host)) => {
            let origin_host = extract_origin_host(origin);
            !origin_host.is_empty() && origin_host.eq_ignore_ascii_case(host.trim())
        }
        _ => false,
    }
}

fn extract_csrf_from_body(body: &[u8]) -> String {
    let form = parse_form_urlencoded(body);
    form.get("_csrf")
        .cloned()
        .or_else(|| {
            serde_json::from_slice::<serde_json::Value>(body)
                .ok()
                .and_then(|v| v.get("_csrf").and_then(|c| c.as_str()).map(String::from))
        })
        .unwrap_or_default()
}

/// Verify cross-origin `Origin` header, `Sec-Fetch-Site: cross-site` (when `Origin` is absent),
/// and cookie-session `_csrf` token on mutating HTTP requests.
/// Requests authenticated via explicit `Authorization: Bearer|Basic` headers are exempt from `_csrf`.
pub fn verify_csrf_with_fetch_site(
    store: &ForgeStore,
    req: &HttpRequest,
    sec_fetch_site: Option<&str>,
) -> Result<(), HttpResponse> {
    if store.corrupt {
        return Err(corrupt_store_response());
    }
    if matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
        return Ok(());
    }
    if let (Some(origin), Some(host)) = (req.origin.as_deref(), req.host.as_deref()) {
        if !extract_origin_host(origin).eq_ignore_ascii_case(host.trim()) {
            return Err(HttpResponse {
                status: 403,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"Forbidden: cross-origin POST rejected (CSRF Origin mismatch).\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
            });
        }
    } else if req.origin.is_none()
        && req.authorization.is_none()
        && req.cookie.is_some()
        && sec_fetch_site.is_some_and(|v| v.trim().eq_ignore_ascii_case("cross-site"))
    {
        return Err(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Forbidden: cross-site cookie mutation rejected (Sec-Fetch-Site: cross-site).\n"
                .to_vec(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        });
    }
    if store.users.is_empty() || req.authorization.is_some() {
        return Ok(());
    }
    let sid = req.cookie.as_deref().and_then(extract_session_cookie_value);
    if let Some(sid) = sid
        && let Some(sess) = store
            .sessions
            .iter()
            .find(|s| session_token_matches(&s.token, sid))
    {
        let provided_owned = extract_csrf_from_body(&req.body);
        if !ct_str_eq(&provided_owned, &sess.csrf_token) {
            return Err(HttpResponse {
                status: 403,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"Forbidden: missing or invalid CSRF token.\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
            });
        }
    }
    Ok(())
}

/// Verify cross-origin `Origin` header and cookie-session `_csrf` token on mutating HTTP requests.
/// Requests authenticated via explicit `Authorization: Bearer|Basic` headers are exempt from `_csrf`.
pub fn verify_csrf_if_mutating(store: &ForgeStore, req: &HttpRequest) -> Result<(), HttpResponse> {
    verify_csrf_with_fetch_site(store, req, req.sec_fetch_site.as_deref())
}

/// Enforce CSRF protection on `POST /logout`: only allow logout with a valid `_csrf` token
/// or an explicit matching same-origin `Origin` header (rejecting cross-site/forged logout).
pub fn verify_logout_csrf(
    store: &ForgeStore,
    req: &HttpRequest,
    sec_fetch_site: Option<&str>,
) -> Result<(), HttpResponse> {
    if store.corrupt {
        return Err(corrupt_store_response());
    }
    if let (Some(origin), Some(host)) = (req.origin.as_deref(), req.host.as_deref()) {
        if !extract_origin_host(origin).eq_ignore_ascii_case(host.trim()) {
            return Err(HttpResponse {
                status: 403,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"Forbidden: cross-origin logout rejected (CSRF Origin mismatch).\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
            });
        }
    } else if req.origin.is_none()
        && sec_fetch_site.is_some_and(|v| v.trim().eq_ignore_ascii_case("cross-site"))
    {
        return Err(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Forbidden: cross-site logout rejected (Sec-Fetch-Site: cross-site).\n".to_vec(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        });
    }
    let sid = req.cookie.as_deref().and_then(extract_session_cookie_value);
    if let Some(sid) = sid
        && let Some(sess) = store
            .sessions
            .iter()
            .find(|s| session_token_matches(&s.token, sid))
    {
        let provided = extract_csrf_from_body(&req.body);
        if ct_str_eq(&provided, &sess.csrf_token) || has_matching_same_origin(req) {
            return Ok(());
        }
        return Err(HttpResponse {
                status: 403,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"Forbidden: logout requires a valid CSRF token or matching same-origin Origin header.\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
            });
    }
    Ok(())
}

/// Check if a write operation is permitted. When zero users are registered, single-user
/// loopback mode allows writes; once users exist, a valid `admin` or `maintainer` session/PAT is required.
pub fn enforce_write_rbac(
    store: &ForgeStore,
    req: &HttpRequest,
) -> Result<Option<String>, HttpResponse> {
    if store.corrupt {
        return Err(corrupt_store_response());
    }
    verify_csrf_if_mutating(store, req)?;
    if store.users.is_empty() {
        return Ok(None);
    }
    enforce_pat_scope(store, req, "repo:write")?;
    match resolve_actor(store, req) {
        Some((user, role)) if role == "admin" || role == "maintainer" => Ok(Some(user)),
        Some((_, role)) => Err(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: format!("Forbidden: role '{role}' does not have write permission.\n")
                .into_bytes(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        }),
        None => {
            if req
                .authorization
                .as_deref()
                .is_some_and(|a| a.starts_with("Bearer ") || a.starts_with("token "))
            {
                return Err(bearer_error_response(
                    401,
                    "invalid_token",
                    None,
                    "Bearer token is invalid or expired.",
                ));
            }
            Err(HttpResponse {
                status: 401,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"Authentication required. Sign in at /login or supply Authorization: Bearer <pat>.\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
            })
        }
    }
}

/// Strict admin-only RBAC gate for `/admin`, `/admin/users/*/role`, and repository deletion.
/// Returns `Ok(())` in single-user bootstrap mode (no registered accounts yet) or when
/// authenticated as `admin`; returns `401` for anonymous and `403` for non-admin roles or CSRF failure.
pub fn enforce_admin_rbac(store: &ForgeStore, req: &HttpRequest) -> Result<(), HttpResponse> {
    if store.corrupt {
        return Err(corrupt_store_response());
    }
    verify_csrf_if_mutating(store, req)?;
    if store.users.is_empty() {
        return Ok(());
    }
    enforce_pat_scope(store, req, "admin")?;
    match resolve_actor(store, req) {
        Some((_, role)) if role == "admin" => Ok(()),
        Some((_, role)) => Err(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: format!("Forbidden: admin role required (current role: '{role}').\n")
                .into_bytes(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        }),
        None => {
            if req
                .authorization
                .as_deref()
                .is_some_and(|a| a.starts_with("Bearer ") || a.starts_with("token "))
            {
                return Err(bearer_error_response(
                    401,
                    "invalid_token",
                    None,
                    "Bearer token is invalid or expired.",
                ));
            }
            Err(HttpResponse {
                status: 401,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"Authentication required: sign in as an admin at /login.\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
            })
        }
    }
}

/// Returns `true` if `req` is authorized to read `store` (always `true` for public repos or
/// single-user bootstrap mode with no registered accounts; for private repos, requires `admin`,
/// `maintainer`, or an explicitly listed collaborator; always `false` if `store.corrupt`).
pub fn can_read_repo(store: &ForgeStore, req: &HttpRequest) -> bool {
    if store.corrupt {
        return false;
    }
    if !store.is_private() || store.users.is_empty() {
        return true;
    }
    match resolve_actor(store, req) {
        Some((user, role)) => {
            role == "admin"
                || role == "maintainer"
                || store.collaborators.iter().any(|c| c == &user)
        }
        None => false,
    }
}

/// Enforce `ForgeStore::visibility == "private"` on Web UI and REST API read endpoints.
pub fn enforce_read_visibility(store: &ForgeStore, req: &HttpRequest) -> Result<(), HttpResponse> {
    if store.corrupt {
        return Err(corrupt_store_response());
    }
    if can_read_repo(store, req) {
        return Ok(());
    }
    match resolve_actor(store, req) {
        Some(_) => Err(HttpResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Forbidden: private repository access denied.\n".to_vec(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        }),
        None => Err(HttpResponse {
            status: 401,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Authentication required: sign in at /login to view this private repository.\n"
                .to_vec(),
            www_authenticate: Some("Basic realm=\"arks\"".into()),
            extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
        }),
    }
}

fn sanitize_single_line_label(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0' && !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}
