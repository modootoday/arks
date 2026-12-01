//! Self-hosted multi-user auth, session cookies, RBAC, self-service SSH keys & PATs,
//! RFC 8628 self-hosted OAuth Device Flow, and unified `/api/v1/*` JSON REST API
//! sharing the single atomic `ForgeStore`.

use super::store::{
    DeployKeyRecord, DeviceCodeRecord, ForgeStore, PatRecord, SessionRecord, SshKeyRecord,
    UserAccount, now_unix, parse_form_urlencoded, parse_labels_csv,
};
use super::{ActiveTab, RepoContext, WEB_UI_CSP, format_timestamp, render_page, render_view};
use crate::http::{HttpRequest, HttpResponse};
use crate::web::core::ctx::{SessionCtx, UiCtx, UserRole};
use crate::web::core::html::{Attr, HtmlBuf, Render};
use crate::web::core::route::AppRoute;
use crate::web::ui::components::{Badge, BadgeTone, Card, Form, TextInput};
use arks_repo::Repository;
use sha2::{Digest, Sha256};
use std::fs;
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

use subtle::ConstantTimeEq;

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
    if s.len() % 2 != 0 {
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
    if rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut buf)
        .is_err()
    {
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
        {
            if !val.is_empty() {
                return Some(val);
            }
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
    if bytes.len() % 4 != 0 {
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
    for chunk in bytes.chunks_exact(4) {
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
    if let Some(b64) = auth.strip_prefix("Basic ") {
        if let Some(decoded) = decode_base64_basic(b64.trim()) {
            if let Some((user, secret)) = decoded.split_once(':') {
                let secret_hash = sha256_hex(secret.as_bytes());
                return store.pats.iter().find(|p| {
                    ct_str_eq(&p.token_hash, &secret_hash)
                        && !p.is_expired(now)
                        && (user.is_empty() || p.username == user)
                });
            }
        }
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
    if let Some(pat) = find_matching_pat(store, req, now) {
        if !pat.has_scope(required_scope) {
            return Err(bearer_error_response(
                403,
                "insufficient_scope",
                Some(required_scope),
                &format!("Token is missing required scope `{required_scope}`."),
            ));
        }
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
        if let Some(b64) = auth.strip_prefix("Basic ") {
            if let Some(decoded) = decode_base64_basic(b64.trim()) {
                if let Some((user, secret)) = decoded.split_once(':') {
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
                        {
                            if verify_user_password(&acct.username, secret, &acct.password_hash) {
                                return Some((acct.username.clone(), acct.role.clone()));
                            }
                        }
                        if !user.is_empty() {
                            record_login_failure_for(client_ip, user);
                        }
                    }
                }
            }
        }
        // Never fall back to cookie sessions when an explicit Authorization header failed.
        return None;
    }
    if let Some(ref cookie_hdr) = req.cookie {
        if let Some(val) = extract_session_cookie_value(cookie_hdr) {
            if let Some(sess) = store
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
        }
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
    if let Some(sid) = sid {
        if let Some(sess) = store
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
    if let Some(sid) = sid {
        if let Some(sess) = store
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

/// Render `GET /login`.
pub fn render_login(_repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let login_action = ctx.url(AppRoute::Login);
    let register_href = ctx.url(AppRoute::Register);
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Sign in — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el(
                "div",
                &[Attr::Class("card u-max-w-sm u-center-box")],
                |c: &mut HtmlBuf| {
                    c.el("div", &[Attr::Class("card-header")], |h: &mut HtmlBuf| {
                        h.el("strong", &[], "Sign in to arks Forge");
                    });
                    Form::post(
                        ctx,
                        &login_action,
                        "card-body u-stack u-gap-25",
                        |f: &mut HtmlBuf| {
                            TextInput::text("username", "", "Username")
                                .required()
                                .render_to(f);
                            TextInput::password("password", "Password")
                                .required()
                                .render_to(f);
                            TextInput::text("totp", "", "6-digit 2FA code (if enabled)")
                                .render_to(f);
                            f.el(
                                "button",
                                &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                                "Sign in",
                            );
                            f.el("div", &[Attr::Class("muted")], |d: &mut HtmlBuf| {
                                d.text("New here? ");
                                d.el("a", &[Attr::Href(&register_href)], "Create an account");
                            });
                        },
                    )
                    .render_to(c);
                },
            );
        },
    )
}

/// Render `GET /register`.
pub fn render_register(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let store = ctx.forge_store(repo.common_dir());
    let first_user = store.users.is_empty();
    let reg_action = ctx.url(AppRoute::Register);
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Register — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el(
                "div",
                &[Attr::Class("card u-max-w-sm u-center-box")],
                |c: &mut HtmlBuf| {
                    c.el("div", &[Attr::Class("card-header")], |h: &mut HtmlBuf| {
                        h.el("strong", &[], "Register Account");
                    });
                    Form::post(
                        ctx,
                        &reg_action,
                        "card-body u-stack u-gap-25",
                        |f: &mut HtmlBuf| {
                            f.el("p", &[Attr::Class("muted u-m-0")], |p: &mut HtmlBuf| {
                                if first_user {
                                    p.text("First registered account automatically receives the ");
                                    p.el("strong", &[], "admin");
                                    p.text(" role.");
                                } else {
                                    p.text("New accounts receive the ");
                                    p.el("strong", &[], "maintainer");
                                    p.text(" role (or choose reader).");
                                }
                            });
                            TextInput::text("username", "", "Username")
                                .required()
                                .render_to(f);
                            TextInput::password("password", "Password")
                                .required()
                                .render_to(f);
                            f.el(
                                "select",
                                &[Attr::Class("input"), Attr::Name("role")],
                                |s: &mut HtmlBuf| {
                                    s.el("option", &[Attr::Value("maintainer")], "maintainer");
                                    s.el("option", &[Attr::Value("reader")], "reader");
                                },
                            );
                            f.el(
                                "button",
                                &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                                "Create Account",
                            );
                        },
                    )
                    .render_to(c);
                },
            );
        },
    )
}

/// Handle `POST /register`.
pub fn handle_register(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    if registration_disabled() {
        return render_page(
            403,
            ctx,
            ActiveTab::Settings,
            "Registration Disabled",
            "Public self-registration is disabled by operator policy (ARKS_DISABLE_REGISTRATION).",
        );
    }
    let form = parse_form_urlencoded(&req.body);
    let username = form.get("username").map(|s| s.trim()).unwrap_or("");
    let password = form.get("password").map(String::as_str).unwrap_or("");
    if username.is_empty() || password.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid registration",
            "Username and password are required.",
        );
    }
    if password.chars().count() < MIN_PASSWORD_LEN {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Password too short",
            "Password must be at least 8 characters.",
        );
    }
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    if store
        .users
        .iter()
        .any(|u| u.username.eq_ignore_ascii_case(username))
    {
        return render_page(
            409,
            ctx,
            ActiveTab::Settings,
            "Account exists",
            "Username is already registered.",
        );
    }
    let role = if store.users.is_empty() {
        "admin".to_string()
    } else if default_registration_role() == "reader" {
        "reader".to_string()
    } else {
        match form.get("role").map(String::as_str) {
            Some("reader") => "reader".to_string(),
            _ => "maintainer".to_string(),
        }
    };
    let now = now_unix();
    store.users.push(UserAccount {
        username: username.to_string(),
        password_hash: hash_user_password(username, password),
        role,
        ssh_keys: Vec::new(),
        created_at: now,
        totp_secret_b32: None,
        recovery_codes: Vec::new(),
        external_ids: Vec::new(),
    });
    let tok = generate_token("arks_sess_");
    let csrf = generate_token("csrf_");
    store.sessions.push(SessionRecord {
        token: hash_session_token(&tok),
        username: username.to_string(),
        csrf_token: csrf,
        expires_at: now + SESSION_ABS_SECS,
        last_seen_at: now,
    });
    let _ = store.commit();
    super::admin_2fa::record_audit(
        repo.common_dir(),
        username,
        "auth.register",
        &audit_req_meta(req),
    );
    let mut resp = ctx.redirect("/");
    resp.extra_headers
        .push(("Set-Cookie".into(), session_cookie_header(&tok, req, false)));
    resp
}

static LOGIN_FAILURES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<i64>>>,
> = std::sync::OnceLock::new();

fn login_limit_key(client_ip: &str, username: &str) -> String {
    format!("{}:{}", client_ip.trim(), username.to_ascii_lowercase())
}

pub(crate) fn is_login_rate_limited_for(client_ip: &str, username: &str) -> bool {
    let now = now_unix();
    let map =
        LOGIN_FAILURES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let Ok(mut guard) = map.lock() else {
        return false;
    };
    let entry = guard
        .entry(login_limit_key(client_ip, username))
        .or_default();
    entry.retain(|&ts| now - ts < 60);
    entry.len() >= 10
}

pub(crate) fn record_login_failure_for(client_ip: &str, username: &str) {
    let now = now_unix();
    let map =
        LOGIN_FAILURES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(mut guard) = map.lock() {
        let entry = guard
            .entry(login_limit_key(client_ip, username))
            .or_default();
        entry.retain(|&ts| now - ts < 60);
        entry.push(now);
    }
}

#[allow(dead_code)]
pub(crate) fn is_login_rate_limited(username: &str) -> bool {
    is_login_rate_limited_for("", username)
}

#[allow(dead_code)]
pub(crate) fn record_login_failure(username: &str) {
    record_login_failure_for("", username);
}

/// Handle `POST /login`.
pub fn handle_login(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let username = form.get("username").map(|s| s.trim()).unwrap_or("");
    let password = form.get("password").map(String::as_str).unwrap_or("");
    let client_ip = req.client_ip().unwrap_or("");
    if is_login_rate_limited_for(client_ip, username) {
        let mut resp = render_page(
            429,
            ctx,
            ActiveTab::Settings,
            "Too Many Requests",
            "<div class=\"card\"><div class=\"card-body\">Too many failed login attempts. Try again in 60 seconds.</div></div>",
        );
        resp.extra_headers.push(("Retry-After".into(), "60".into()));
        return resp;
    }
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let Some(acct) = store
        .users
        .iter()
        .find(|u| {
            u.username == username && verify_user_password(username, password, &u.password_hash)
        })
        .cloned()
    else {
        record_login_failure_for(client_ip, username);
        drop(store);
        super::admin_2fa::record_audit(
            repo.common_dir(),
            if username.is_empty() {
                "anonymous"
            } else {
                username
            },
            "auth.login.failure",
            &audit_req_meta(req),
        );
        return render_page(
            401,
            ctx,
            ActiveTab::Settings,
            "Invalid credentials",
            "<div class=\"card\"><div class=\"card-body\">Invalid username or password.</div></div>",
        );
    };
    if let Some(ref secret) = acct.totp_secret_b32 {
        let totp = form.get("totp").map(|s| s.trim()).unwrap_or("");
        let totp_ok = super::admin_2fa::verify_totp_window(secret, totp, now_unix());
        let mut used_recovery = false;
        if !totp_ok {
            if let Some(u) = store.users.iter_mut().find(|u| u.username == username) {
                if let Some(pos) = u.recovery_codes.iter().position(|c| ct_str_eq(c, totp)) {
                    u.recovery_codes.remove(pos);
                    used_recovery = true;
                }
            }
        }
        if !totp_ok && !used_recovery {
            record_login_failure_for(client_ip, username);
            drop(store);
            super::admin_2fa::record_audit(
                repo.common_dir(),
                username,
                "auth.login.failure",
                &format!("reason=totp {}", audit_req_meta(req)),
            );
            return render_page(
                401,
                ctx,
                ActiveTab::Settings,
                "2FA Required",
                "<div class=\"card\"><div class=\"card-body\">Valid 6-digit TOTP 2FA code or recovery code required.</div></div>",
            );
        }
    }
    // Transparently upgrade legacy or lower-iteration password hashes on login.
    if password_needs_rehash(&acct.password_hash) {
        if let Some(u) = store.users.iter_mut().find(|u| u.username == username) {
            u.password_hash = hash_user_password(username, password);
        }
    }
    let now = now_unix();
    let tok = generate_token("arks_sess_");
    let csrf = generate_token("csrf_");
    store.sessions.push(SessionRecord {
        token: hash_session_token(&tok),
        username: username.to_string(),
        csrf_token: csrf,
        expires_at: now + SESSION_ABS_SECS,
        last_seen_at: now,
    });
    let _ = store.commit();
    super::admin_2fa::record_audit(
        repo.common_dir(),
        username,
        "auth.login.success",
        &audit_req_meta(req),
    );
    let mut resp = ctx.redirect("/");
    resp.extra_headers
        .push(("Set-Cookie".into(), session_cookie_header(&tok, req, false)));
    resp
}

/// Handle `POST /logout` (requires valid CSRF token or matching same-origin `Origin`).
pub fn handle_logout(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if let Err(denied) = verify_logout_csrf(&store, req, req.sec_fetch_site.as_deref()) {
        return denied;
    }
    let actor = resolve_actor(&store, req).map(|(u, _)| u);
    if let Some(ref cookie_hdr) = req.cookie {
        if let Some(val) = extract_session_cookie_value(cookie_hdr) {
            store
                .sessions
                .retain(|s| !session_token_matches(&s.token, val));
        }
    }
    let _ = store.commit();
    if let Some(user) = actor {
        super::admin_2fa::record_audit(
            repo.common_dir(),
            &user,
            "auth.logout",
            &audit_req_meta(req),
        );
    }
    let mut resp = ctx.redirect("/login");
    resp.extra_headers
        .push(("Set-Cookie".into(), session_cookie_header("", req, true)));
    resp
}

/// Key types accepted by both the Web UI and `ssh_serve` (exact parity per I-5).
const ALLOWED_OPENSSH_KEY_TYPES: &[&str] = &["ssh-ed25519"];

/// Compute the OpenSSH SHA-256 fingerprint (`SHA256:<unpadded-base64>`) for a validated key line.
pub fn ssh_key_fingerprint(public_key: &str) -> Option<String> {
    use base64::Engine as _;
    let mut parts = public_key.split_whitespace();
    let _key_type = parts.next()?;
    let key_b64 = parts.next()?;
    let wire = base64::engine::general_purpose::STANDARD
        .decode(key_b64)
        .ok()?;
    let digest = Sha256::digest(&wire);
    let b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest);
    Some(format!("SHA256:{b64}"))
}

/// Strictly validate and normalize an OpenSSH public key line (`SEC-03`).
///
/// Rejects `\r`, `\n`, NUL, control characters, authorized_keys option prefixes
/// (such as `command="..."`, `from="..."`, `restrict`), unknown key types, and
/// malformed/short base64 key blobs.
pub fn validate_openssh_public_key(raw: &str) -> Result<String, String> {
    use base64::Engine as _;
    if raw
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return Err("SSH public key must be a single line without CR, LF, or control chars".into());
    }
    let trimmed = raw.trim_matches([' ', '\t']);
    if trimmed.is_empty() {
        return Err("SSH public key cannot be empty".into());
    }
    let mut parts = trimmed.splitn(3, [' ', '\t']);
    let key_type = parts.next().unwrap_or("");
    if !ALLOWED_OPENSSH_KEY_TYPES.contains(&key_type) {
        return Err(format!(
            "unsupported or unsafe SSH key type/prefix `{key_type}`"
        ));
    }
    let rest_after_type = trimmed[key_type.len()..].trim_start_matches([' ', '\t']);
    let (key_b64, comment) = match rest_after_type.find([' ', '\t']) {
        Some(idx) => (
            &rest_after_type[..idx],
            rest_after_type[idx..].trim_matches([' ', '\t']),
        ),
        None => (rest_after_type, ""),
    };
    if key_b64.is_empty() {
        return Err("SSH public key is missing base64 key blob".into());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(key_b64)
        .map_err(|e| format!("invalid base64 SSH key blob: {e}"))?;
    if decoded.len() < 16 {
        return Err("SSH public key blob is too short".into());
    }
    if comment.is_empty() {
        Ok(format!("{key_type} {key_b64}"))
    } else {
        Ok(format!("{key_type} {key_b64} {comment}"))
    }
}

fn sanitize_single_line_label(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0' && !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// Sync all registered user SSH public keys and repo deploy keys atomically to
/// `<git_dir>/arks/forge/authorized_keys` (or active legacy `<git_dir>/arks-forge/authorized_keys`).
pub(crate) fn sync_authorized_keys(git_dir: &Path, store: &ForgeStore) {
    let path = super::store::active_forge_dir(git_dir).join("authorized_keys");
    let mut lines = Vec::new();
    for u in &store.users {
        let safe_user = sanitize_single_line_label(&u.username);
        for k in &u.ssh_keys {
            let Ok(clean_key) = validate_openssh_public_key(&k.public_key) else {
                continue;
            };
            let safe_title = sanitize_single_line_label(&k.title);
            lines.push(format!("# {safe_user} ({safe_title})\n{clean_key}"));
        }
    }
    for dk in &store.deploy_keys {
        let Ok(clean_key) = validate_openssh_public_key(&dk.public_key) else {
            continue;
        };
        let safe_title = sanitize_single_line_label(&dk.title);
        let mode = if dk.read_only { "ro" } else { "rw" };
        lines.push(format!(
            "# deploy-key#{} ({safe_title}, {mode})\n{clean_key}",
            dk.id
        ));
    }
    let payload = if lines.is_empty() {
        String::new()
    } else {
        lines.join("\n") + "\n"
    };
    let _ = super::store::atomic_write_file(&path, payload.as_bytes());
}

/// Render `GET /settings/keys` — self-service SSH key management.
pub fn render_ssh_keys(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let store = ctx.forge_store(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let actor = resolve_actor(&store, req)
        .map(|(u, _)| u)
        .unwrap_or_else(|| "operator".into());
    let add_action = ctx.path("/settings/keys");
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("SSH Keys — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el("div", &[Attr::Class("toolbar")], |tb: &mut HtmlBuf| {
                tb.el("strong", &[], "SSH Public Keys");
                tb.el("span", &[Attr::Class("muted")], |s: &mut HtmlBuf| {
                    s.text("Synced to ");
                    s.el("code", &[], "arks/forge/authorized_keys");
                });
            });
            Card::flush_simple("Registered Keys", |c: &mut HtmlBuf| {
                c.el("table", &[Attr::Class("tree-table")], |t: &mut HtmlBuf| {
                    let mut count = 0usize;
                    for u in &store.users {
                        for (idx, k) in u.ssh_keys.iter().enumerate() {
                            count += 1;
                            let user_badge = format!("@{}", u.username);
                            let fp = if !k.fingerprint.is_empty() {
                                k.fingerprint.clone()
                            } else {
                                ssh_key_fingerprint(&k.public_key).unwrap_or_default()
                            };
                            let key_preview: String = k.public_key.chars().take(60).collect();
                            let del_action =
                                ctx.path(&format!("/settings/keys/{}/{idx}/delete", u.username));
                            t.el("tr", &[], |tr: &mut HtmlBuf| {
                                tr.el("td", &[], |td: &mut HtmlBuf| {
                                    td.el("strong", &[], k.title.as_str());
                                    td.text(" ");
                                    Badge::new(&user_badge, BadgeTone::Neutral).render_to(td);
                                    if !fp.is_empty() {
                                        td.el("div", &[Attr::Class("mono u-text-sm")], fp.as_str());
                                    }
                                    td.el(
                                        "div",
                                        &[Attr::Class("muted mono u-text-sm")],
                                        key_preview.as_str(),
                                    );
                                });
                                tr.el("td", &[Attr::Class("u-right")], |td: &mut HtmlBuf| {
                                    Form::post(ctx, &del_action, "", |f: &mut HtmlBuf| {
                                        f.el(
                                            "button",
                                            &[Attr::Class("btn"), Attr::Type("submit")],
                                            "Delete",
                                        );
                                    })
                                    .render_to(td);
                                });
                            });
                        }
                    }
                    if count == 0 {
                        t.el("tr", &[], |tr: &mut HtmlBuf| {
                            tr.el(
                                "td",
                                &[Attr::Colspan("2"), Attr::Class("muted")],
                                "No SSH public keys registered yet.",
                            );
                        });
                    }
                });
            })
            .render_to(out);
            Card::flush_simple("Add SSH Key", |c: &mut HtmlBuf| {
                Form::post(
                    ctx,
                    &add_action,
                    "card-body u-stack u-gap-25",
                    |f: &mut HtmlBuf| {
                        TextInput::text("username", &actor, "Username")
                            .required()
                            .render_to(f);
                        TextInput::text("title", "", "Key title (e.g. Laptop Ed25519)")
                            .required()
                            .render_to(f);
                        f.el(
                            "textarea",
                            &[
                                Attr::Class("input mono"),
                                Attr::Name("public_key"),
                                Attr::Rows("3"),
                                Attr::Placeholder("ssh-ed25519 AAAA..."),
                                Attr::Required,
                            ],
                            (),
                        );
                        f.el(
                            "button",
                            &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                            "Add SSH Key",
                        );
                    },
                )
                .render_to(c);
            })
            .render_to(out);
        },
    )
}

/// Handle `POST /settings/keys`.
pub fn handle_add_ssh_key(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let raw_title = form.get("title").map(String::as_str).unwrap_or("");
    if raw_title.contains(['\r', '\n', '\0']) {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid SSH key title",
            "SSH key title must not contain newlines or control characters.",
        );
    }
    let title = sanitize_single_line_label(raw_title);
    let raw_pubkey = form.get("public_key").map(String::as_str).unwrap_or("");
    if title.is_empty() || raw_pubkey.trim_matches([' ', '\t']).is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid SSH key",
            "Title and public key are required.",
        );
    }
    let normalized_pubkey = match validate_openssh_public_key(raw_pubkey) {
        Ok(k) => k,
        Err(msg) => {
            return render_view(
                400,
                ctx,
                ActiveTab::Settings,
                "Invalid SSH public key",
                |out: &mut HtmlBuf| {
                    out.el("div", &[Attr::Class("card")], |c: &mut HtmlBuf| {
                        c.el("div", &[Attr::Class("card-body")], msg.as_str());
                    });
                },
            );
        }
    };
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let username = resolve_actor(&store, req)
        .map(|(u, _)| u)
        .or_else(|| form.get("username").map(|s| sanitize_single_line_label(s)))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "operator".into());
    let fp = ssh_key_fingerprint(&normalized_pubkey).unwrap_or_default();
    if let Some(user) = store.users.iter_mut().find(|u| u.username == username) {
        user.ssh_keys.push(SshKeyRecord {
            title: title.clone(),
            public_key: normalized_pubkey,
            added_at: now_unix(),
            fingerprint: fp.clone(),
        });
    } else {
        store.users.push(UserAccount {
            username: username.clone(),
            password_hash: String::new(),
            role: "maintainer".into(),
            ssh_keys: vec![SshKeyRecord {
                title: title.clone(),
                public_key: normalized_pubkey,
                added_at: now_unix(),
                fingerprint: fp.clone(),
            }],
            created_at: now_unix(),
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
    }
    sync_authorized_keys(repo.common_dir(), &store);
    let _ = store.commit();
    super::admin_2fa::record_audit(
        repo.common_dir(),
        &username,
        "auth.ssh_key.added",
        &format!("title={title} fp={fp} {}", audit_req_meta(req)),
    );
    ctx.redirect("/settings/keys")
}

/// Handle `POST /settings/keys/{user}/{idx}/delete` removing an SSH public key and
/// atomically re-syncing `authorized_keys`.
pub fn handle_delete_ssh_key(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
    user: &str,
    idx_str: &str,
) -> HttpResponse {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    if !store.users.is_empty() {
        match resolve_actor(&store, req) {
            Some((actor, role)) if role == "admin" || actor == user => {}
            Some(_) => {
                return HttpResponse {
                    status: 403,
                    content_type: "text/plain; charset=utf-8".into(),
                    body: b"Forbidden: you may only delete your own SSH keys unless admin.\n"
                        .to_vec(),
                    www_authenticate: None,
                    extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
                };
            }
            None => {
                return HttpResponse {
                    status: 401,
                    content_type: "text/plain; charset=utf-8".into(),
                    body: b"Authentication required.\n".to_vec(),
                    www_authenticate: None,
                    extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
                };
            }
        }
    }
    let Ok(idx) = idx_str.parse::<usize>() else {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid key index",
            "Invalid SSH key index.",
        );
    };
    let Some(acct) = store.users.iter_mut().find(|u| u.username == user) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Settings,
            "Not found",
            "User not found.",
        );
    };
    if idx >= acct.ssh_keys.len() {
        return render_page(
            404,
            ctx,
            ActiveTab::Settings,
            "Not found",
            "SSH key not found.",
        );
    }
    acct.ssh_keys.remove(idx);
    sync_authorized_keys(repo.common_dir(), &store);
    let _ = store.commit();
    ctx.redirect("/settings/keys")
}

/// Render `GET /settings/tokens` — Personal Access Token management.
pub fn render_tokens(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let store = ctx.forge_store(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let actor_ctx = resolve_actor(&store, req);
    let bootstrap = store.users.is_empty();
    let actor = actor_ctx
        .as_ref()
        .map(|(u, _)| u.clone())
        .unwrap_or_else(|| "operator".into());
    let visible: Vec<&PatRecord> = store
        .pats
        .iter()
        .filter(|p| pat_access_allowed(&store, actor_ctx.as_ref(), &p.username))
        .collect();
    let create_action = ctx.path("/settings/tokens");
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Tokens — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el("div", &[Attr::Class("toolbar")], |tb: &mut HtmlBuf| {
                tb.el("strong", &[], "Personal Access Tokens (PAT)");
            });
            Card::flush_simple("Active Tokens", |c: &mut HtmlBuf| {
                c.el("table", &[Attr::Class("tree-table")], |t: &mut HtmlBuf| {
                    if visible.is_empty() {
                        t.el("tr", &[], |tr: &mut HtmlBuf| {
                            tr.el(
                                "td",
                                &[Attr::Colspan("2"), Attr::Class("muted")],
                                "No Personal Access Tokens issued yet.",
                            );
                        });
                    } else {
                        for p in &visible {
                            let user_badge = format!("@{}", p.username);
                            let prefix_lbl = format!("{}…", p.prefix);
                            let created = format_timestamp(p.created_at);
                            let revoke_action =
                                ctx.path(&format!("/settings/tokens/{}/revoke", p.id));
                            t.el("tr", &[], |tr: &mut HtmlBuf| {
                                tr.el("td", &[], |td: &mut HtmlBuf| {
                                    td.el("strong", &[], p.name.as_str());
                                    td.text(" ");
                                    Badge::new(&user_badge, BadgeTone::Neutral).render_to(td);
                                    td.text(" ");
                                    td.el("code", &[Attr::Class("muted")], prefix_lbl.as_str());
                                    td.text(" ");
                                    td.el("span", &[Attr::Class("muted")], created.as_str());
                                });
                                tr.el("td", &[Attr::Class("u-right")], |td: &mut HtmlBuf| {
                                    Form::post(ctx, &revoke_action, "", |f: &mut HtmlBuf| {
                                        f.el(
                                            "button",
                                            &[Attr::Class("btn"), Attr::Type("submit")],
                                            "Revoke",
                                        );
                                    })
                                    .render_to(td);
                                });
                            });
                        }
                    }
                });
            })
            .render_to(out);
            Card::flush_simple("Generate Token", |c: &mut HtmlBuf| {
                Form::post(
                    ctx,
                    &create_action,
                    "card-body u-flex u-gap-2 u-wrap",
                    |f: &mut HtmlBuf| {
                        if bootstrap {
                            TextInput::text("username", &actor, "Username")
                                .required()
                                .render_to(f);
                        }
                        TextInput::text("name", "", "Token label (e.g. CI bot)")
                            .with_class("u-grow-2")
                            .required()
                            .render_to(f);
                        f.el(
                            "button",
                            &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                            "Generate PAT",
                        );
                    },
                )
                .render_to(c);
            })
            .render_to(out);
        },
    )
}

/// Handle `POST /settings/tokens` — creates a new PAT and displays it once.
pub fn handle_create_token(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let name = form
        .get("name")
        .map(|s| s.trim())
        .unwrap_or("default-token");
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    // Once any user exists, a PAT is always minted for the authenticated actor;
    // the form `username` field is honored only in zero-user bootstrap mode.
    let username = match resolve_actor(&store, req) {
        Some((u, _)) => u,
        None if store.users.is_empty() => form
            .get("username")
            .map(|s| sanitize_single_line_label(s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "operator".into()),
        None => return auth_required_response(),
    };
    // Parse optional comma/space-separated PAT scopes (default: repo:read, repo:write).
    let scopes: Vec<String> = match form
        .get("scopes")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let mut out = Vec::new();
            for s in raw
                .split([',', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !VALID_PAT_SCOPES.contains(&s) {
                    return render_page(
                        400,
                        ctx,
                        ActiveTab::Settings,
                        "Invalid PAT scope",
                        "Unsupported PAT scope requested.",
                    );
                }
                if !out.iter().any(|x| x == s) {
                    out.push(s.to_string());
                }
            }
            out
        }
        None => vec!["repo:read".into(), "repo:write".into()],
    };
    let now = now_unix();
    let expires_at = form
        .get("expires_days")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&d| d > 0)
        .map(|d| now + d.saturating_mul(86_400));
    let raw_tok = generate_token("arks_pat_");
    let id = store.next_pat_id.max(1);
    store.next_pat_id = id + 1;
    store.pats.push(PatRecord {
        id,
        username: username.clone(),
        name: name.to_string(),
        token_hash: sha256_hex(raw_tok.as_bytes()),
        prefix: raw_tok.chars().take(14).collect(),
        created_at: now,
        scopes,
        expires_at,
        last_used_at: None,
    });
    let _ = store.commit();
    super::admin_2fa::record_audit(
        repo.common_dir(),
        &username,
        "pat.created",
        &format!("{username}#{id} {}", audit_req_meta(req)),
    );
    let back_href = ctx.path("/settings/tokens");
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        "Token Created",
        |out: &mut HtmlBuf| {
            Card::flush_simple("Token Created (copy now)", |c: &mut HtmlBuf| {
                c.el("div", &[Attr::Class("card-body")], |b: &mut HtmlBuf| {
                    b.el("p", &[], "Your new Personal Access Token:");
                    b.el("pre", &[Attr::Class("mono")], raw_tok.as_str());
                    b.el(
                        "a",
                        &[Attr::Class("btn"), Attr::Href(&back_href)],
                        "Back to Tokens",
                    );
                });
            })
            .render_to(out);
        },
    )
}

/// Handle `POST /settings/tokens/<id>/revoke`.
/// Only the token owner or an admin may revoke a PAT (zero-user bootstrap mode excepted).
pub fn handle_revoke_token(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
    id_str: &str,
) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return ctx.redirect("/settings/tokens");
    };
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    let actor = resolve_actor(&store, req);
    let Some(owner) = store
        .pats
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.username.clone())
    else {
        return ctx.redirect("/settings/tokens");
    };
    if !pat_access_allowed(&store, actor.as_ref(), &owner) {
        return if actor.is_none() {
            auth_required_response()
        } else {
            forbidden_text_response(
                "Forbidden: you may only revoke your own tokens unless admin.\n",
            )
        };
    }
    store.pats.retain(|p| p.id != id);
    let _ = store.commit();
    let who = actor.map(|(u, _)| u).unwrap_or_else(|| "operator".into());
    super::admin_2fa::record_audit(
        repo.common_dir(),
        &who,
        "pat.revoked",
        &format!("{owner}#{id} {}", audit_req_meta(req)),
    );
    ctx.redirect("/settings/tokens")
}

/// PAT visibility / revocation rule: zero-user bootstrap mode, the token owner, or an admin.
pub(crate) fn pat_access_allowed(
    store: &ForgeStore,
    actor: Option<&(String, String)>,
    pat_owner: &str,
) -> bool {
    if store.users.is_empty() {
        return true;
    }
    matches!(actor, Some((u, role)) if role == "admin" || u == pat_owner)
}

fn auth_required_response() -> HttpResponse {
    HttpResponse {
        status: 401,
        content_type: "text/plain; charset=utf-8".into(),
        body: b"Authentication required.\n".to_vec(),
        www_authenticate: None,
        extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
    }
}

fn forbidden_text_response(msg: &str) -> HttpResponse {
    HttpResponse {
        status: 403,
        content_type: "text/plain; charset=utf-8".into(),
        body: msg.as_bytes().to_vec(),
        www_authenticate: None,
        extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
    }
}

/// Self-hosted RFC 8628 `POST /login/device/code`.
pub fn handle_device_code(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_json_response();
    }
    let device_code = generate_token("arks_dev_");
    let raw_hex = sha256_hex(device_code.as_bytes()).to_ascii_uppercase();
    let user_code = format!("{}-{}", &raw_hex[..4], &raw_hex[4..8]);
    let interval = 5u64;
    store.device_codes.push(DeviceCodeRecord {
        device_code: device_code.clone(),
        user_code: user_code.clone(),
        approved_user: None,
        expires_at: now_unix() + 600,
        denied: false,
        last_polled_at: 0,
        interval,
    });
    let _ = store.commit();
    let verification_uri = format!("{}login/device", ctx.clone_url);
    json_response(
        200,
        &serde_json::json!({
            "device_code": device_code,
            "user_code": user_code,
            "verification_uri": verification_uri,
            "expires_in": 600,
            "interval": interval
        }),
    )
}

/// Render `GET /login/device` browser approval form.
pub fn render_device_approve(_repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let action = ctx.path("/login/device");
    render_view(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Authorize Device — {}", ctx.name),
        |out: &mut HtmlBuf| {
            out.el(
                "div",
                &[Attr::Class("card u-max-w-md u-center-box")],
                |c: &mut HtmlBuf| {
                    c.el("div", &[Attr::Class("card-header")], |h: &mut HtmlBuf| {
                        h.el("strong", &[], "Authorize CLI Device");
                    });
                    Form::post(
                        ctx,
                        &action,
                        "card-body u-stack u-gap-25",
                        |f: &mut HtmlBuf| {
                            TextInput::text("user_code", "", "XXXX-YYYY")
                                .with_class("mono")
                                .required()
                                .render_to(f);
                            TextInput::text("username", "", "Username (default: operator)")
                                .render_to(f);
                            f.el(
                                "button",
                                &[Attr::Class("btn btn-primary"), Attr::Type("submit")],
                                "Approve Device",
                            );
                        },
                    )
                    .render_to(c);
                },
            );
        },
    )
}

/// Handle `POST /login/device` marking `user_code` as approved or denied (`action=deny`).
pub fn handle_device_approve(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let code = form.get("user_code").map(|s| s.trim()).unwrap_or("");
    let deny = form.get("action").map(|s| s.trim()) == Some("deny");
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_response();
    }
    if let Err(denied_resp) = verify_csrf_if_mutating(&store, req) {
        return denied_resp;
    }
    let user = if store.users.is_empty() {
        form.get("username")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| "operator".into())
    } else {
        match resolve_actor(&store, req) {
            Some((u, _)) => u,
            None => {
                return HttpResponse {
                    status: 401,
                    content_type: "text/plain; charset=utf-8".into(),
                    body:
                        b"Authentication required: sign in at /login before authorizing a device.\n"
                            .to_vec(),
                    www_authenticate: Some("Basic realm=\"arks\"".into()),
                    extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
                };
            }
        }
    };
    if let Some(rec) = store
        .device_codes
        .iter_mut()
        .find(|d| d.user_code.eq_ignore_ascii_case(code))
    {
        if deny {
            rec.denied = true;
            let _ = store.commit();
            return render_page(
                200,
                ctx,
                ActiveTab::Settings,
                "Device Denied",
                "<div class=\"card\"><div class=\"card-body\">Device authorization request was denied.</div></div>",
            );
        }
        rec.approved_user = Some(user);
        let _ = store.commit();
        return render_page(
            200,
            ctx,
            ActiveTab::Settings,
            "Device Authorized",
            "<div class=\"card\"><div class=\"card-body\">Device authorized! You may return to your terminal.</div></div>",
        );
    }
    render_page(
        404,
        ctx,
        ActiveTab::Settings,
        "Invalid code",
        "<div class=\"card\"><div class=\"card-body\">Unknown or expired device user code.</div></div>",
    )
}

/// Self-hosted RFC 8628 + OAuth 2.1 `POST /login/oauth/access_token`.
pub fn handle_device_token(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    if let Some(resp) = super::oauth_oidc::try_handle_oauth_token_grant(repo, req) {
        return resp;
    }
    let form = parse_form_urlencoded(&req.body);
    let device_code = form.get("device_code").map(|s| s.trim()).unwrap_or("");
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_json_response();
    }
    let now = now_unix();
    let Some(idx) = store
        .device_codes
        .iter()
        .position(|d| d.device_code == device_code)
    else {
        return json_response(400, &serde_json::json!({"error": "invalid_grant"}));
    };
    if store.device_codes[idx].denied {
        store.device_codes.remove(idx);
        let _ = store.commit();
        return json_response(400, &serde_json::json!({"error": "access_denied"}));
    }
    if store.device_codes[idx].expires_at < now {
        store.device_codes.remove(idx);
        let _ = store.commit();
        return json_response(400, &serde_json::json!({"error": "expired_token"}));
    }
    let Some(approved_user) = store.device_codes[idx].approved_user.clone() else {
        let rec = &mut store.device_codes[idx];
        let min_gap = rec.interval.max(1) as i64;
        if rec.last_polled_at > 0 && now.saturating_sub(rec.last_polled_at) < min_gap {
            rec.interval = rec.interval.saturating_add(5);
            rec.last_polled_at = now;
            let next_interval = rec.interval;
            let _ = store.commit();
            return json_response(
                400,
                &serde_json::json!({"error": "slow_down", "interval": next_interval}),
            );
        }
        rec.last_polled_at = now;
        let _ = store.commit();
        return json_response(400, &serde_json::json!({"error": "authorization_pending"}));
    };
    store.device_codes.remove(idx);
    let raw_tok = generate_token("arks_pat_");
    let id = store.next_pat_id.max(1);
    store.next_pat_id = id + 1;
    store.pats.push(PatRecord {
        id,
        username: approved_user,
        name: "oauth-device-cli".into(),
        token_hash: sha256_hex(raw_tok.as_bytes()),
        prefix: raw_tok.chars().take(14).collect(),
        created_at: now,
        scopes: vec!["repo:read".into(), "repo:write".into()],
        expires_at: None,
        last_used_at: None,
    });
    let _ = store.commit();
    json_response(
        200,
        &serde_json::json!({
            "access_token": raw_tok,
            "token_type": "bearer",
            "scope": "repo"
        }),
    )
}

/// Unified `/api/v1/*` and GitHub-compatible `/repos/{owner}/{repo}/*` JSON REST API
/// backed by the exact same `ForgeStore` as the Web UI (eliminates :8080 vs :3920 split-brain).
pub fn handle_unified_api(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let path = req.path.as_str();
    if path != "/api/v1" && !path.starts_with("/repos/") && !path.starts_with("/api/v1/") {
        return None;
    }
    if let Err(resp) = crate::web::api::standards::check_body_quota(req) {
        return Some(resp);
    }
    let client_key = req.client_ip().unwrap_or("loopback");
    let rl = crate::web::api::standards::check_api_rate_limit(client_key);
    if !rl.allowed {
        return Some(crate::web::api::standards::rate_limit_exceeded_response(
            path, rl,
        ));
    }
    let mut resp = handle_unified_api_inner(repo, ctx, req)?;
    if req.method == "GET" {
        crate::web::api::standards::apply_etag_and_conditional_get(req, &mut resp);
    }
    crate::web::api::standards::attach_rate_limit_headers(&mut resp, rl);
    Some(resp)
}

fn handle_unified_api_inner(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let path = req.path.as_str();

    // Read-only GET requests must never acquire the per-repo write mutex or deep-clone ForgeStore.
    if req.method == "GET" {
        return handle_unified_api_get(repo, ctx, req);
    }

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return Some(corrupt_store_json_response());
    }

    // GitHub-compatible `/repos/{owner}/{repo}/...` bridge for `arks pr` / `arks issue` / `arks release`.
    if let Some(rest) = path.strip_prefix("/repos/") {
        if let Err(denied) = enforce_read_visibility(&store, req) {
            return Some(denied);
        }
        let mut parts = rest.splitn(3, '/');
        let _owner = parts.next().unwrap_or("");
        let _repo_name = parts.next().unwrap_or("");
        let sub = parts.next().unwrap_or("");
        let method = req.method.as_str();
        if store.archived {
            return Some(json_response(
                403,
                &serde_json::json!({"message": "Repository is archived (read-only)"}),
            ));
        }
        if method == "POST" && sub == "issues" {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let title = parsed
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if title.is_empty() {
                return Some(json_response(
                    422,
                    &serde_json::json!({"message": "title is required"}),
                ));
            }
            let body = parsed
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let author = actor.unwrap_or_else(|| "api".into());
            let id = store.create_issue(
                title.to_string(),
                body.clone(),
                author.clone(),
                Vec::new(),
                None,
            );
            let _ = store.commit();
            return Some(json_response(
                201,
                &serde_json::json!({
                    "number": id,
                    "id": id,
                    "title": title,
                    "body": body,
                    "state": "open",
                    "user": { "login": author },
                    "html_url": format!("/issues/{id}"),
                }),
            ));
        }
        if method == "PATCH" {
            if let Some(id_str) = sub.strip_prefix("issues/") {
                if let Ok(id) = id_str.parse::<u64>() {
                    if let Err(resp) = enforce_write_rbac(&store, req) {
                        return Some(resp);
                    }
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&req.body).unwrap_or_default();
                    if let Some(i) = store.issues.iter_mut().find(|i| i.id == id) {
                        if let Some(t) = parsed.get("title").and_then(|v| v.as_str()) {
                            i.title = t.to_string();
                        }
                        if let Some(b) = parsed.get("body").and_then(|v| v.as_str()) {
                            i.body = b.to_string();
                        }
                        if let Some(st) = parsed.get("state").and_then(|v| v.as_str()) {
                            i.state = st.to_string();
                        }
                        let out = serde_json::json!({
                            "number": i.id,
                            "title": i.title,
                            "body": i.body,
                            "state": i.state,
                        });
                        let _ = store.commit();
                        return Some(json_response(200, &out));
                    }
                    return Some(json_response(
                        404,
                        &serde_json::json!({"message": "Not Found"}),
                    ));
                }
            }
        }
        if method == "POST" {
            if let Some(rest_iss) = sub.strip_prefix("issues/") {
                if let Some(id_str) = rest_iss.strip_suffix("/comments") {
                    if let Ok(id) = id_str.parse::<u64>() {
                        let actor = match enforce_write_rbac(&store, req) {
                            Ok(a) => a,
                            Err(resp) => return Some(resp),
                        };
                        let parsed: serde_json::Value =
                            serde_json::from_slice(&req.body).unwrap_or_default();
                        let body = parsed
                            .get("body")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        if body.is_empty() {
                            return Some(json_response(
                                422,
                                &serde_json::json!({"message": "body is required"}),
                            ));
                        }
                        let author = actor.unwrap_or_else(|| "api".into());
                        if store.add_issue_comment(id, author.clone(), body.clone()) {
                            let _ = store.commit();
                            return Some(json_response(
                                201,
                                &serde_json::json!({"body": body, "user": {"login": author}}),
                            ));
                        }
                        return Some(json_response(
                            404,
                            &serde_json::json!({"message": "Not Found"}),
                        ));
                    }
                }
            }
        }
        if method == "POST" && sub == "pulls" {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let title = parsed
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let head = parsed
                .get("head")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let base = parsed
                .get("base")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or(&ctx.default_branch);
            if title.is_empty() || head.is_empty() {
                return Some(json_response(
                    422,
                    &serde_json::json!({"message": "title and head are required"}),
                ));
            }
            let body = parsed
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let draft = parsed
                .get("draft")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let num = store.next_pr_number.max(1);
            store.next_pr_number = num + 1;
            let author = actor.unwrap_or_else(|| "api".into());
            store.pull_requests.push(super::store::PullRequestRecord {
                number: num,
                title: title.to_string(),
                body: body.clone(),
                head_branch: head.to_string(),
                base_branch: base.to_string(),
                draft,
                state: "open".into(),
                author: author.clone(),
                created_at: now_unix(),
                inline_comments: Vec::new(),
                reviewers: Vec::new(),
            });
            let _ = store.commit();
            return Some(json_response(
                201,
                &serde_json::json!({
                    "number": num,
                    "title": title,
                    "body": body,
                    "state": "open",
                    "draft": draft,
                    "head": {"ref": head},
                    "base": {"ref": base},
                    "user": {"login": author},
                    "html_url": format!("/pulls/{head}"),
                }),
            ));
        }
        if method == "POST" && sub == "releases" {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let tag = parsed
                .get("tag_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if tag.is_empty() {
                return Some(json_response(
                    422,
                    &serde_json::json!({"message": "tag_name is required"}),
                ));
            }
            let name = parsed
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(tag)
                .to_string();
            let notes = parsed
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let id = store.next_release_id.max(1);
            store.next_release_id = id + 1;
            let author = actor.unwrap_or_else(|| "api".into());
            store.releases.push(super::store::ReleaseRecord {
                id,
                tag: tag.to_string(),
                title: name.clone(),
                notes: notes.clone(),
                draft: parsed
                    .get("draft")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                prerelease: parsed
                    .get("prerelease")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                author: author.clone(),
                created_at: now_unix(),
                assets: Vec::new(),
            });
            let _ = store.commit();
            let payload = serde_json::json!({
                "action": "published",
                "release": { "id": id, "tag_name": tag, "name": name },
            })
            .to_string();
            let _ = crate::ops::enqueue_job(
                repo.common_dir(),
                "webhook.release",
                serde_json::json!({"event": "release", "payload": payload}),
                5,
            );
            return Some(json_response(
                201,
                &serde_json::json!({
                    "id": id,
                    "tag_name": tag,
                    "name": name,
                    "body": notes,
                    "author": {"login": author},
                    "html_url": "/releases",
                }),
            ));
        }
        if req.method == "POST" && sub == "keys" {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed = match crate::web::api::problem::parse_json_body::<serde_json::Value>(req) {
                Ok(v) => v,
                Err(resp) => return Some(resp),
            };
            let title = parsed
                .get("title")
                .and_then(|v| v.as_str())
                .map(sanitize_single_line_label)
                .unwrap_or_default();
            let raw_key = parsed.get("key").and_then(|v| v.as_str()).unwrap_or("");
            if title.is_empty() || raw_key.trim().is_empty() {
                return Some(crate::web::api::problem::bad_request(
                    path,
                    "title and key are required",
                ));
            }
            let normalized = match validate_openssh_public_key(raw_key) {
                Ok(k) => k,
                Err(e) => return Some(crate::web::api::problem::bad_request(path, &e)),
            };
            let read_only = parsed
                .get("read_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let fp = ssh_key_fingerprint(&normalized).unwrap_or_default();
            let id = store.next_deploy_key_id.max(1);
            store.next_deploy_key_id = id + 1;
            let now = now_unix();
            store.deploy_keys.push(DeployKeyRecord {
                id,
                title: title.clone(),
                public_key: normalized.clone(),
                fingerprint: fp.clone(),
                read_only,
                added_at: now,
            });
            sync_authorized_keys(repo.common_dir(), &store);
            let _ = store.commit();
            let who = actor.unwrap_or_else(|| "api".into());
            super::admin_2fa::record_audit(
                repo.common_dir(),
                &who,
                "auth.deploy_key.added",
                &format!("id={id} fp={fp} {}", audit_req_meta(req)),
            );
            return Some(json_response(
                201,
                &serde_json::json!({
                    "id": id,
                    "title": title,
                    "key": normalized,
                    "fingerprint": fp,
                    "read_only": read_only,
                    "added_at": now,
                }),
            ));
        }
        if req.method == "DELETE" {
            if let Some(id_str) = sub.strip_prefix("keys/") {
                let actor = match enforce_write_rbac(&store, req) {
                    Ok(a) => a,
                    Err(resp) => return Some(resp),
                };
                let Ok(id) = id_str.parse::<u64>() else {
                    return Some(crate::web::api::problem::bad_request(
                        path,
                        "invalid deploy key id",
                    ));
                };
                let before = store.deploy_keys.len();
                store.deploy_keys.retain(|k| k.id != id);
                if store.deploy_keys.len() == before {
                    return Some(crate::web::api::problem::not_found(
                        path,
                        "deploy key not found",
                    ));
                }
                sync_authorized_keys(repo.common_dir(), &store);
                let _ = store.commit();
                let who = actor.unwrap_or_else(|| "api".into());
                super::admin_2fa::record_audit(
                    repo.common_dir(),
                    &who,
                    "auth.deploy_key.deleted",
                    &format!("id={id} {}", audit_req_meta(req)),
                );
                return Some(HttpResponse {
                    status: 204,
                    content_type: "application/json; charset=utf-8".into(),
                    body: Vec::new(),
                    www_authenticate: None,
                    extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
                });
            }
        }
        if method == "POST" && sub == "hooks" {
            let _actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed = match crate::web::api::problem::parse_json_body::<serde_json::Value>(req) {
                Ok(v) => v,
                Err(resp) => return Some(resp),
            };
            let url = parsed
                .get("url")
                .or_else(|| parsed.get("config").and_then(|c| c.get("url")))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Some(crate::web::api::problem::bad_request(
                    path,
                    "webhook url must start with http:// or https://",
                ));
            }
            let secret = parsed
                .get("secret")
                .or_else(|| parsed.get("config").and_then(|c| c.get("secret")))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let events: Vec<String> = parsed
                .get("events")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| e.as_str().map(String::from))
                        .collect()
                })
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| vec!["push".into(), "release".into()]);
            let id = store.next_webhook_id.max(1);
            store.next_webhook_id = id + 1;
            store.webhooks.push(super::store::WebhookRecord {
                id,
                url: url.to_string(),
                secret,
                events: events.clone(),
                active: true,
                created_at: now_unix(),
            });
            let _ = store.commit();
            return Some(json_response(
                201,
                &serde_json::json!({
                    "id": id,
                    "url": url,
                    "events": events,
                    "active": true,
                }),
            ));
        }
        if method == "DELETE" {
            if let Some(id_str) = sub.strip_prefix("hooks/") {
                let _actor = match enforce_write_rbac(&store, req) {
                    Ok(a) => a,
                    Err(resp) => return Some(resp),
                };
                let Ok(id) = id_str.parse::<u64>() else {
                    return Some(crate::web::api::problem::bad_request(
                        path,
                        "invalid webhook id",
                    ));
                };
                let before = store.webhooks.len();
                store.webhooks.retain(|w| w.id != id);
                if store.webhooks.len() == before {
                    return Some(crate::web::api::problem::not_found(
                        path,
                        "webhook not found",
                    ));
                }
                let _ = store.commit();
                return Some(HttpResponse {
                    status: 204,
                    content_type: "application/json; charset=utf-8".into(),
                    body: Vec::new(),
                    www_authenticate: None,
                    extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
                });
            }
        }
        return Some(crate::web::api::problem::not_found(
            path,
            "unknown /repos API endpoint on arks serve listener",
        ));
    }

    if !path.starts_with("/api/v1/") {
        return Some(crate::web::api::problem::method_not_allowed(
            path,
            "GET, HEAD, OPTIONS",
        ));
    }
    if let Err(denied) = enforce_read_visibility(&store, req) {
        return Some(denied);
    }
    if store.archived {
        return Some(crate::web::api::problem::forbidden(
            path,
            "repository is archived (read-only)",
        ));
    }
    if req.method == "DELETE" {
        if let Some(name) = path.strip_prefix("/api/v1/leases/") {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
                return Some(crate::web::api::problem::bad_request(
                    path,
                    "invalid lease name",
                ));
            }
            let mut removed = false;
            for dir in [
                super::store::server_leases_dir(repo.common_dir()),
                super::store::legacy_server_leases_dir(repo.common_dir()),
            ] {
                let lease_path = dir.join(name);
                if lease_path.is_file() {
                    let _ = fs::remove_file(&lease_path);
                    removed = true;
                }
            }
            if removed {
                let who = actor.unwrap_or_else(|| "api".into());
                drop(store);
                super::admin_2fa::record_audit(
                    repo.common_dir(),
                    &who,
                    "lease.force_unlocked",
                    name,
                );
                return Some(json_response(
                    200,
                    &serde_json::json!({"deleted": true, "lease": name}),
                ));
            }
            return Some(crate::web::api::problem::not_found(path, "lease not found"));
        }
    }
    match (req.method.as_str(), path) {
        ("POST", "/api/v1/issues") => {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let is_form = req.header("content-type").is_some_and(|ct| {
                ct.to_ascii_lowercase()
                    .starts_with("application/x-www-form-urlencoded")
            });
            let parsed: serde_json::Value = if is_form {
                let f = parse_form_urlencoded(&req.body);
                serde_json::to_value(f).unwrap_or_default()
            } else {
                match crate::web::api::parse_json_body::<serde_json::Value>(req) {
                    Ok(v) => v,
                    Err(resp) => return Some(resp),
                }
            };
            let title = parsed
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if title.is_empty() {
                return Some(crate::web::api::problem::bad_request(
                    path,
                    "title is required",
                ));
            }
            let body = parsed
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let author = actor
                .or_else(|| {
                    parsed
                        .get("author")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                })
                .unwrap_or_else(|| "api".into());
            let labels = parsed
                .get("labels")
                .and_then(|v| v.as_str())
                .map(parse_labels_csv)
                .unwrap_or_default();
            let id = store.create_issue(title.to_string(), body, author, labels, None);
            let created = store.issues.iter().find(|i| i.id == id).cloned();
            let _ = store.commit();
            Some(json_serialize_response(201, &created))
        }
        _ => Some(crate::web::api::problem::not_found(
            path,
            "unknown /api/v1 endpoint",
        )),
    }
}

/// Lock-free GET dispatch for `/repos/{owner}/{repo}/*` and `/api/v1/*` using
/// shared cached [`Arc<ForgeStore>`](ForgeStore::load_shared).
fn handle_unified_api_get(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let path = req.path.as_str();
    let store = ForgeStore::load_shared(repo.common_dir());
    if store.corrupt {
        return Some(corrupt_store_json_response());
    }

    if let Some(rest) = path.strip_prefix("/repos/") {
        if let Err(denied) = enforce_read_visibility(&store, req) {
            return Some(denied);
        }
        let mut parts = rest.splitn(3, '/');
        let _owner = parts.next().unwrap_or("");
        let _repo_name = parts.next().unwrap_or("");
        let sub = parts.next().unwrap_or("");
        if sub.is_empty() {
            return Some(json_response(
                200,
                &serde_json::json!({
                    "name": ctx.name,
                    "description": ctx.description,
                    "default_branch": ctx.default_branch,
                    "private": store.visibility == "private",
                    "archived": store.archived,
                }),
            ));
        }
        if sub == "keys" {
            let items: Vec<serde_json::Value> = store
                .deploy_keys
                .iter()
                .map(|k| {
                    serde_json::json!({
                        "id": k.id,
                        "title": k.title,
                        "key": k.public_key,
                        "fingerprint": k.fingerprint,
                        "read_only": k.read_only,
                        "added_at": k.added_at,
                    })
                })
                .collect();
            return Some(json_response(200, &serde_json::Value::Array(items)));
        }
        if sub == "hooks" {
            let items: Vec<serde_json::Value> = store
                .webhooks
                .iter()
                .map(|w| {
                    serde_json::json!({
                        "id": w.id,
                        "url": w.url,
                        "events": w.events,
                        "active": w.active,
                        "created_at": w.created_at,
                    })
                })
                .collect();
            return Some(json_response(200, &serde_json::Value::Array(items)));
        }
        if sub == "issues" {
            let params = crate::web::api::standards::PageParams::from_query(&req.query);
            let (slice, total) = crate::web::api::standards::paginate_slice(&store.issues, params);
            let items: Vec<serde_json::Value> = slice
                .iter()
                .map(|i| {
                    serde_json::json!({
                        "number": i.id,
                        "id": i.id,
                        "title": i.title,
                        "body": i.body,
                        "state": i.state,
                        "user": { "login": i.author },
                        "labels": i.labels.iter().map(|l| serde_json::json!({"name": l})).collect::<Vec<_>>(),
                        "html_url": format!("/issues/{}", i.id),
                    })
                })
                .collect();
            let mut resp = json_response(200, &serde_json::Value::Array(items));
            crate::web::api::standards::attach_pagination_headers(&mut resp, path, params, total);
            return Some(resp);
        }
        if let Some(id_str) = sub.strip_prefix("issues/") {
            if let Ok(id) = id_str.parse::<u64>() {
                if let Some(i) = store.issues.iter().find(|i| i.id == id) {
                    return Some(json_response(
                        200,
                        &serde_json::json!({
                            "number": i.id,
                            "id": i.id,
                            "title": i.title,
                            "body": i.body,
                            "state": i.state,
                            "user": { "login": i.author },
                            "labels": i.labels.iter().map(|l| serde_json::json!({"name": l})).collect::<Vec<_>>(),
                            "html_url": format!("/issues/{}", i.id),
                        }),
                    ));
                }
                return Some(json_response(
                    404,
                    &serde_json::json!({"message": "Not Found"}),
                ));
            }
        }
        if sub == "pulls" {
            let items: Vec<serde_json::Value> = store
                .pull_requests
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "number": p.number,
                        "id": p.number,
                        "title": p.title,
                        "body": p.body,
                        "state": p.state,
                        "head": { "ref": p.head_branch },
                        "base": { "ref": p.base_branch },
                        "user": { "login": p.author },
                        "html_url": format!("/pulls/{}", p.head_branch),
                    })
                })
                .collect();
            return Some(json_response(200, &serde_json::Value::Array(items)));
        }
        if sub == "releases" {
            let items: Vec<serde_json::Value> = store
                .releases
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "id": r.id,
                        "tag_name": r.tag,
                        "name": r.title,
                        "body": r.notes,
                        "author": { "login": r.author },
                        "html_url": "/releases",
                    })
                })
                .collect();
            return Some(json_response(200, &serde_json::Value::Array(items)));
        }
        if sub == "actions/runs" {
            let runs: Vec<serde_json::Value> = store
                .workflow_runs
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "id": r.id,
                        "name": r.workflow,
                        "status": r.status,
                        "conclusion": r.status,
                        "created_at": r.started_at,
                        "html_url": format!("/actions/runs/{}", r.id),
                    })
                })
                .collect();
            return Some(json_response(
                200,
                &serde_json::json!({
                    "total_count": runs.len(),
                    "workflow_runs": runs,
                }),
            ));
        }
        return Some(crate::web::api::problem::not_found(
            path,
            "unknown /repos API endpoint on arks serve listener",
        ));
    }

    // Public discovery and OpenAPI 3.1.0 specification (RA-OAS-2, RA-DSC-1).
    if path == "/api/v1" {
        return Some(json_response(
            200,
            &serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "openapi": "/api/v1/openapi.json",
                "health": "/healthz",
                "livez": "/livez",
                "readyz": "/readyz",
            }),
        ));
    }
    if path == "/api/v1/openapi.json" {
        return Some(HttpResponse {
            status: 200,
            content_type: "application/json; charset=utf-8".into(),
            body: crate::web::api::openapi_json_pretty(true).into_bytes(),
            www_authenticate: None,
            extra_headers: vec![
                ("X-Content-Type-Options".into(), "nosniff".into()),
                ("Cache-Control".into(), "no-cache".into()),
            ],
        });
    }

    if let Err(denied) = enforce_read_visibility(&store, req) {
        return Some(denied);
    }
    match path {
        "/api/v1/repo" => Some(json_response(
            200,
            &serde_json::json!({
                "name": ctx.name,
                "description": ctx.description,
                "default_branch": ctx.default_branch,
                "archived": store.archived,
                "branches": ctx.branches.len(),
                "tags": ctx.tags.len(),
                "issues_count": store.issues.len(),
                "releases_count": store.releases.len(),
            }),
        )),
        "/api/v1/leases" => {
            let mut leases = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            for lease_dir in [
                super::store::server_leases_dir(repo.common_dir()),
                super::store::legacy_server_leases_dir(repo.common_dir()),
            ] {
                if let Ok(entries) = fs::read_dir(&lease_dir) {
                    for entry in entries.flatten() {
                        if entry.path().is_file() {
                            let name = entry.file_name().to_string_lossy().to_string();
                            if seen.insert(name.clone()) {
                                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                                leases.push(serde_json::json!({ "name": name, "bytes": size }));
                            }
                        }
                    }
                }
            }
            Some(json_response(200, &serde_json::Value::Array(leases)))
        }
        "/api/v1/issues" => Some(json_serialize_response(200, &store.issues)),
        "/api/v1/pulls" => Some(json_serialize_response(200, &store.pull_requests)),
        "/api/v1/releases" => Some(json_serialize_response(200, &store.releases)),
        _ => Some(crate::web::api::problem::not_found(
            path,
            "unknown /api/v1 endpoint",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(name: &str, role: &str, pw: &str, totp: Option<&str>) -> UserAccount {
        UserAccount {
            username: name.into(),
            password_hash: hash_user_password(name, pw),
            role: role.into(),
            ssh_keys: Vec::new(),
            created_at: 0,
            totp_secret_b32: totp.map(str::to_string),
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        }
    }

    fn basic(user: &str, secret: &str) -> HttpRequest {
        use base64::Engine as _;
        let mut r = HttpRequest::new("GET", "/info/refs", "", Vec::new());
        let b64 = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{secret}"));
        r.authorization = Some(format!("Basic {b64}"));
        r
    }

    #[test]
    fn basic_password_is_rejected_when_totp_is_enabled() {
        let mut store = ForgeStore::default();
        store.users.push(acct(
            "alice",
            "maintainer",
            "pw-alice",
            Some("JBSWY3DPEHPK3PXP"),
        ));
        store.users.push(acct("bob", "maintainer", "pw-bob", None));
        assert!(resolve_actor(&store, &basic("alice", "pw-alice")).is_none());
        assert_eq!(
            resolve_actor(&store, &basic("bob", "pw-bob")).map(|(u, _)| u),
            Some("bob".to_string())
        );
        // A PAT still authenticates a 2FA-enabled account over Basic auth.
        store.pats.push(PatRecord {
            id: 1,
            username: "alice".into(),
            name: "ci".into(),
            token_hash: sha256_hex(b"arks_pat_secret"),
            prefix: "arks_pat_secr".into(),
            created_at: 0,
            scopes: Vec::new(),
            expires_at: None,
            last_used_at: None,
        });
        assert_eq!(
            resolve_actor(&store, &basic("alice", "arks_pat_secret")).map(|(u, _)| u),
            Some("alice".to_string())
        );
    }

    #[test]
    fn pat_access_is_owner_or_admin_once_users_exist() {
        let mut store = ForgeStore::default();
        assert!(
            pat_access_allowed(&store, None, "anyone"),
            "bootstrap mode stays open"
        );
        store.users.push(acct("root", "admin", "x", None));
        store.users.push(acct("bob", "maintainer", "x", None));
        let bob = ("bob".to_string(), "maintainer".to_string());
        let root = ("root".to_string(), "admin".to_string());
        assert!(pat_access_allowed(&store, Some(&bob), "bob"));
        assert!(!pat_access_allowed(&store, Some(&bob), "root"));
        assert!(pat_access_allowed(&store, Some(&root), "bob"));
        assert!(!pat_access_allowed(&store, None, "bob"));
    }

    #[test]
    fn last_admin_cannot_be_demoted() {
        use super::super::admin_2fa::would_remove_last_admin;
        let users = vec![
            acct("root", "admin", "x", None),
            acct("bob", "maintainer", "x", None),
        ];
        assert!(would_remove_last_admin(&users, "root", "maintainer"));
        assert!(!would_remove_last_admin(&users, "root", "admin"));
        assert!(!would_remove_last_admin(&users, "bob", "reader"));
        let two = vec![acct("a", "admin", "x", None), acct("b", "admin", "x", None)];
        assert!(!would_remove_last_admin(&two, "a", "reader"));
    }

    #[test]
    fn pbkdf2_hmac_sha256_known_answer_vectors() {
        // Standard PBKDF2-HMAC-SHA256 KAT (password="password", salt="salt", c=1, dkLen=32)
        let dk1 = pbkdf2_hmac_sha256_32(b"password", b"salt", 1);
        assert_eq!(
            hex_encode(&dk1),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        // c=2
        let dk2 = pbkdf2_hmac_sha256_32(b"password", b"salt", 2);
        assert_eq!(
            hex_encode(&dk2),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
    }

    #[test]
    fn password_hash_uses_pbkdf2_and_supports_legacy() {
        let h1 = hash_user_password("alice", "hunter2");
        let h2 = hash_user_password("alice", "hunter2");
        assert!(h1.starts_with("pbkdf2_sha256$600000$"));
        assert!(!password_needs_rehash(&h1));
        assert!(password_needs_rehash("pbkdf2_sha256$100000$00$00"));
        assert_ne!(h1, h2, "per-password random salt must differ");
        assert!(verify_user_password("alice", "hunter2", &h1));
        assert!(!verify_user_password("alice", "wrong", &h1));

        // Legacy arks-pw-v1 backwards compatibility
        let legacy = sha256_hex(b"arks-pw-v1:alice:oldpass");
        assert!(verify_user_password("alice", "oldpass", &legacy));
        assert!(!verify_user_password("alice", "wrong", &legacy));
    }

    #[test]
    fn csprng_tokens_have_192_bits_and_unique() {
        let t1 = generate_token("arks_sess_");
        let t2 = generate_token("arks_sess_");
        assert_eq!(t1.len(), "arks_sess_".len() + 48);
        assert_ne!(t1, t2);
    }

    #[test]
    fn mandatory_csrf_rejects_omitted_token_for_cookie_sessions() {
        let mut store = ForgeStore::default();
        store.users.push(UserAccount {
            username: "admin".into(),
            password_hash: hash_user_password("admin", "pw"),
            role: "admin".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.sessions.push(SessionRecord {
            token: "tok_abc".into(),
            username: "admin".into(),
            csrf_token: "csrf_xyz".into(),
            expires_at: now_unix() + 3600,
            last_seen_at: 0,
        });

        let mut req_missing = HttpRequest::new("POST", "/issues", "", b"title=hello".to_vec());
        req_missing.cookie = Some("arks_session=tok_abc".into());
        let err = enforce_write_rbac(&store, &req_missing).unwrap_err();
        assert_eq!(err.status, 403);

        let mut req_valid = HttpRequest::new(
            "POST",
            "/issues",
            "",
            b"title=hello&_csrf=csrf_xyz".to_vec(),
        );
        req_valid.cookie = Some("arks_session=tok_abc".into());
        assert_eq!(
            enforce_write_rbac(&store, &req_valid).unwrap(),
            Some("admin".into())
        );
    }

    #[test]
    fn secure_cookie_flag_follows_https_scheme() {
        let http_req = HttpRequest::new("POST", "/login", "", Vec::new());
        assert!(!session_cookie_header("t", &http_req, false).contains("Secure"));

        let mut https_req = HttpRequest::new("POST", "/login", "", Vec::new());
        https_req.forwarded_proto = Some("https".into());
        assert!(session_cookie_header("t", &https_req, false).contains("; Secure"));
    }

    #[test]
    fn openssh_public_key_validator_blocks_injection_and_accepts_valid_keys() {
        let valid_ed25519 = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey alice@example.invalid";
        assert_eq!(
            validate_openssh_public_key(valid_ed25519).unwrap(),
            valid_ed25519
        );

        // Reject option prefixes, newlines, CR, NUL, unknown types, and invalid base64.
        assert!(
            validate_openssh_public_key(
                "command=\"/bin/sh\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey"
            )
            .is_err()
        );
        assert!(validate_openssh_public_key(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey\nssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey"
        )
        .is_err());
        assert!(
            validate_openssh_public_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey\rcomment")
                .is_err()
        );
        assert!(
            validate_openssh_public_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey\0").is_err()
        );
        assert!(validate_openssh_public_key("ssh-dss AAAAB3NzaC1kc3MAAACBTest").is_err());
        assert!(validate_openssh_public_key("ssh-ed25519 !!!not-base64!!!").is_err());
        assert!(validate_openssh_public_key("ssh-ed25519 AQID").is_err());
    }

    #[test]
    fn add_and_delete_ssh_key_enforces_validation_rbac_and_syncs_authorized_keys() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "demo", "Demo").unwrap();
        let repo = Repository::open(&bare).unwrap();
        {
            let mut st = ForgeStore::lock_mut(repo.common_dir());
            st.users.push(UserAccount {
                username: "alice".into(),
                password_hash: hash_user_password("alice", "pw"),
                role: "maintainer".into(),
                ssh_keys: Vec::new(),
                created_at: 1,
                totp_secret_b32: None,
                recovery_codes: Vec::new(),
                external_ids: Vec::new(),
            });
            st.users.push(UserAccount {
                username: "bob".into(),
                password_hash: hash_user_password("bob", "pw"),
                role: "maintainer".into(),
                ssh_keys: Vec::new(),
                created_at: 1,
                totp_secret_b32: None,
                recovery_codes: Vec::new(),
                external_ids: Vec::new(),
            });
            st.sessions.push(SessionRecord {
                token: "tok_alice".into(),
                username: "alice".into(),
                csrf_token: "csrf_alice".into(),
                expires_at: now_unix() + 3600,
                last_seen_at: 0,
            });
            st.sessions.push(SessionRecord {
                token: "tok_bob".into(),
                username: "bob".into(),
                csrf_token: "csrf_bob".into(),
                expires_at: now_unix() + 3600,
                last_seen_at: 0,
            });
            st.commit().unwrap();
        }
        let ctx = super::super::RepoContext {
            name: "demo".into(),
            description: String::new(),
            default_branch: "main".into(),
            clone_url: "http://127.0.0.1/".into(),
            branches: Vec::new(),
            tags: Vec::new(),
            has_lfs: false,
            mount: crate::web::core::ctx::MountPrefix::root(),
            session: None,
            csrf_override: None,
            htmx: crate::web::core::ctx::HtmxInfo::default(),
            store: None,
        };

        // Title containing newline must be rejected with 400.
        let mut bad_title_req = HttpRequest::new(
            "POST",
            "/settings/keys",
            "",
            b"title=bad%0Atitle&public_key=ssh-ed25519+AAAAC3NzaC1lZDI1NTE5AAAAITestKey&_csrf=csrf_alice"
                .to_vec(),
        );
        bad_title_req.cookie = Some("arks_session=tok_alice".into());
        assert_eq!(handle_add_ssh_key(&repo, &ctx, &bad_title_req).status, 400);

        // Valid add succeeds and writes authorized_keys.
        let mut add_req = HttpRequest::new(
            "POST",
            "/settings/keys",
            "",
            b"title=laptop&public_key=ssh-ed25519+AAAAC3NzaC1lZDI1NTE5AAAAITestKey&_csrf=csrf_alice"
                .to_vec(),
        );
        add_req.cookie = Some("arks_session=tok_alice".into());
        assert_eq!(handle_add_ssh_key(&repo, &ctx, &add_req).status, 303);
        let auth_keys_path =
            super::super::store::forge_dir(repo.common_dir()).join("authorized_keys");
        let auth_keys = fs::read_to_string(&auth_keys_path).unwrap();
        assert!(auth_keys.contains("AAAAC3NzaC1lZDI1NTE5AAAAITestKey"));

        // Non-admin bob cannot delete alice's key.
        let mut bob_del = HttpRequest::new(
            "POST",
            "/settings/keys/alice/0/delete",
            "",
            b"_csrf=csrf_bob".to_vec(),
        );
        bob_del.cookie = Some("arks_session=tok_bob".into());
        assert_eq!(
            handle_delete_ssh_key(&repo, &ctx, &bob_del, "alice", "0").status,
            403
        );

        // Alice can delete her own key and authorized_keys is emptied.
        let mut alice_del = HttpRequest::new(
            "POST",
            "/settings/keys/alice/0/delete",
            "",
            b"_csrf=csrf_alice".to_vec(),
        );
        alice_del.cookie = Some("arks_session=tok_alice".into());
        assert_eq!(
            handle_delete_ssh_key(&repo, &ctx, &alice_del, "alice", "0").status,
            303
        );
        let auth_keys_after = fs::read_to_string(&auth_keys_path).unwrap();
        assert!(!auth_keys_after.contains("AAAAC3NzaC1lZDI1NTE5AAAAITestKey"));
    }

    #[test]
    fn corrupt_store_fails_closed_with_503_across_auth_and_api() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "demo", "Demo").unwrap();
        let repo = Repository::open(&bare).unwrap();
        let forge_dir = super::super::store::forge_dir(repo.common_dir());
        fs::create_dir_all(&forge_dir).unwrap();
        fs::write(forge_dir.join("store.json"), b"{invalid json").unwrap();

        let store = ForgeStore::load_shared(repo.common_dir());
        assert!(store.corrupt);
        assert!(!can_read_repo(
            &store,
            &HttpRequest::new("GET", "/", "", Vec::new())
        ));

        let req = HttpRequest::new("GET", "/api/v1/repo", "", Vec::new());
        let ctx = super::super::RepoContext {
            name: "demo".into(),
            description: String::new(),
            default_branch: "main".into(),
            clone_url: "http://127.0.0.1/".into(),
            branches: Vec::new(),
            tags: Vec::new(),
            has_lfs: false,
            mount: crate::web::core::ctx::MountPrefix::root(),
            session: None,
            csrf_override: None,
            htmx: crate::web::core::ctx::HtmxInfo::default(),
            store: None,
        };
        let resp = handle_unified_api(&repo, &ctx, &req).unwrap();
        assert_eq!(resp.status, 503);
        let write_err =
            enforce_write_rbac(&store, &HttpRequest::new("POST", "/issues", "", Vec::new()))
                .unwrap_err();
        assert_eq!(write_err.status, 503);
    }

    #[test]
    fn logout_csrf_and_sec_fetch_site_cross_site_rejection() {
        let mut store = ForgeStore::default();
        store.users.push(UserAccount {
            username: "admin".into(),
            password_hash: hash_user_password("admin", "pw"),
            role: "admin".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.sessions.push(SessionRecord {
            token: "tok_logout".into(),
            username: "admin".into(),
            csrf_token: "csrf_logout".into(),
            expires_at: now_unix() + 3600,
            last_seen_at: 0,
        });

        // Sec-Fetch-Site: cross-site with Cookie and no Origin must be rejected.
        let mut cross_site = HttpRequest::new("POST", "/issues", "", b"_csrf=csrf_logout".to_vec());
        cross_site.cookie = Some("arks_session=tok_logout".into());
        assert_eq!(
            verify_csrf_with_fetch_site(&store, &cross_site, Some("cross-site"))
                .unwrap_err()
                .status,
            403
        );

        // Logout with cookie and neither _csrf nor matching Origin is rejected with 403.
        let mut forged_logout = HttpRequest::new("POST", "/logout", "", Vec::new());
        forged_logout.cookie = Some("arks_session=tok_logout".into());
        assert_eq!(
            verify_logout_csrf(&store, &forged_logout, None)
                .unwrap_err()
                .status,
            403
        );

        // Logout with valid _csrf succeeds.
        let mut csrf_logout =
            HttpRequest::new("POST", "/logout", "", b"_csrf=csrf_logout".to_vec());
        csrf_logout.cookie = Some("arks_session=tok_logout".into());
        assert!(verify_logout_csrf(&store, &csrf_logout, None).is_ok());

        // Logout with matching same-origin Origin succeeds, mismatched Origin is rejected.
        let mut same_origin_logout = HttpRequest::new("POST", "/logout", "", Vec::new());
        same_origin_logout.cookie = Some("arks_session=tok_logout".into());
        same_origin_logout.host = Some("127.0.0.1:8080".into());
        same_origin_logout.origin = Some("http://127.0.0.1:8080".into());
        assert!(verify_logout_csrf(&store, &same_origin_logout, None).is_ok());

        let mut evil_origin_logout = same_origin_logout.clone();
        evil_origin_logout.origin = Some("https://evil.example.invalid".into());
        assert_eq!(
            verify_logout_csrf(&store, &evil_origin_logout, None)
                .unwrap_err()
                .status,
            403
        );
    }

    #[test]
    fn bogus_authorization_header_does_not_fall_back_to_cookie_session() {
        let mut store = ForgeStore::default();
        store.users.push(UserAccount {
            username: "admin".into(),
            password_hash: hash_user_password("admin", "pw"),
            role: "admin".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.sessions.push(SessionRecord {
            token: "tok_cookie_valid".into(),
            username: "admin".into(),
            csrf_token: "csrf_cookie_valid".into(),
            expires_at: now_unix() + 3600,
            last_seen_at: 0,
        });

        // Bogus Basic header + valid session cookie MUST NOT authenticate or bypass CSRF.
        let mut req_basic_bogus =
            HttpRequest::new("POST", "/issues", "", b"title=csrf_attempt".to_vec());
        req_basic_bogus.authorization = Some("Basic bogus".into());
        req_basic_bogus.cookie = Some("arks_session=tok_cookie_valid".into());
        assert_eq!(resolve_actor(&store, &req_basic_bogus), None);
        assert_eq!(
            enforce_write_rbac(&store, &req_basic_bogus)
                .unwrap_err()
                .status,
            401
        );
        assert_eq!(
            enforce_admin_rbac(&store, &req_basic_bogus)
                .unwrap_err()
                .status,
            401
        );

        // Bogus Bearer header + valid session cookie MUST ALSO return None and fail with 401.
        let mut req_bearer_bogus =
            HttpRequest::new("POST", "/issues", "", b"title=csrf_attempt".to_vec());
        req_bearer_bogus.authorization = Some("Bearer invalid_pat_token".into());
        req_bearer_bogus.cookie = Some("arks_session=tok_cookie_valid".into());
        assert_eq!(resolve_actor(&store, &req_bearer_bogus), None);
        assert_eq!(
            enforce_write_rbac(&store, &req_bearer_bogus)
                .unwrap_err()
                .status,
            401
        );

        // Without Authorization header, cookie session still resolves and enforces CSRF.
        let mut req_cookie_only =
            HttpRequest::new("POST", "/issues", "", b"title=no_csrf".to_vec());
        req_cookie_only.cookie = Some("arks_session=tok_cookie_valid".into());
        assert_eq!(
            resolve_actor(&store, &req_cookie_only),
            Some(("admin".into(), "admin".into()))
        );
        assert_eq!(
            enforce_write_rbac(&store, &req_cookie_only)
                .unwrap_err()
                .status,
            403
        );
    }

    #[test]
    fn server_leases_api_reads_and_deletes_both_canonical_and_legacy_v1_leases() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "leases-demo", "Demo").unwrap();
        let repo = Repository::open(&bare).unwrap();
        let ctx = super::super::RepoContext {
            name: "leases-demo".into(),
            description: String::new(),
            default_branch: "main".into(),
            clone_url: "http://127.0.0.1/".into(),
            branches: Vec::new(),
            tags: Vec::new(),
            has_lfs: false,
            mount: crate::web::core::ctx::MountPrefix::root(),
            session: None,
            csrf_override: None,
            htmx: crate::web::core::ctx::HtmxInfo::default(),
            store: None,
        };

        let canon_dir = super::super::store::server_leases_dir(repo.common_dir());
        let legacy_dir = super::super::store::legacy_server_leases_dir(repo.common_dir());
        fs::create_dir_all(&canon_dir).unwrap();
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(canon_dir.join("canonical.lease"), b"canon").unwrap();
        fs::write(legacy_dir.join("legacy.lease"), b"old").unwrap();
        // Shared name present in both dirs must not be duplicated in listing.
        fs::write(canon_dir.join("shared.lease"), b"new-body").unwrap();
        fs::write(legacy_dir.join("shared.lease"), b"old-body").unwrap();

        let list_req = HttpRequest::new("GET", "/api/v1/leases", "", Vec::new());
        let list_resp = handle_unified_api(&repo, &ctx, &list_req).unwrap();
        assert_eq!(list_resp.status, 200);
        let list: Vec<serde_json::Value> = serde_json::from_slice(&list_resp.body).unwrap();
        let mut names: Vec<String> = list
            .iter()
            .filter_map(|v| v.get("name").and_then(|s| s.as_str()).map(String::from))
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "canonical.lease".to_string(),
                "legacy.lease".to_string(),
                "shared.lease".to_string(),
            ]
        );

        // DELETE removes legacy lease cleanly.
        let del_legacy = HttpRequest::new("DELETE", "/api/v1/leases/legacy.lease", "", Vec::new());
        assert_eq!(
            handle_unified_api(&repo, &ctx, &del_legacy).unwrap().status,
            200
        );
        assert!(!legacy_dir.join("legacy.lease").exists());

        // DELETE removes canonical lease cleanly.
        let del_canon =
            HttpRequest::new("DELETE", "/api/v1/leases/canonical.lease", "", Vec::new());
        assert_eq!(
            handle_unified_api(&repo, &ctx, &del_canon).unwrap().status,
            200
        );
        assert!(!canon_dir.join("canonical.lease").exists());
    }

    #[test]
    fn every_serve_route_in_api_routes_returns_non_404_and_unknown_returns_json_404() {
        let dir = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("objects")).unwrap();
        fs::create_dir_all(dir.path().join("refs/heads")).unwrap();
        fs::write(dir.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(dir.path().join("arks-leases")).unwrap();
        fs::write(dir.path().join("arks-leases/demo"), b"{}").unwrap();
        ForgeStore::update(dir.path(), |s| {
            s.create_issue(
                "Seed".into(),
                "body".into(),
                "alice".into(),
                Vec::new(),
                None,
            );
        })
        .unwrap();

        let repo = Repository::open(dir.path()).unwrap();
        let req_ctx = HttpRequest::new("GET", "/api/v1", "", Vec::new());
        let shared = ForgeStore::load_shared(repo.common_dir());
        let ctx = RepoContext::from_request(
            &repo,
            &req_ctx,
            crate::web::core::ctx::MountPrefix::root(),
            shared,
            None,
        );

        for route in crate::web::api::API_ROUTES {
            if route.surface != crate::web::api::ApiSurface::Serve
                || route.line != crate::web::api::ReleaseLine::Both
                || route.pattern.starts_with("/info/lfs")
            {
                continue;
            }
            let path = route
                .pattern
                .replace("{owner}", "acme")
                .replace("{repo}", "demo")
                .replace("{number}", "1")
                .replace("{name}", "demo");
            let body = if matches!(route.method, "POST" | "PATCH") {
                b"{\"title\":\"T\",\"body\":\"B\",\"head\":\"feat\",\"base\":\"main\",\"tag_name\":\"v1\"}".to_vec()
            } else {
                Vec::new()
            };
            let req = HttpRequest::new(route.method, &path, "", body)
                .with_header("Content-Type", "application/json");
            let resp = handle_unified_api(&repo, &ctx, &req)
                .unwrap_or_else(|| panic!("serve route {} {} returned None", route.method, path));
            assert_ne!(
                resp.status, 404,
                "documented serve route {} {} returned 404",
                route.method, path
            );
        }

        // Runtime /api/v1/openapi.json matches generated spec byte-for-byte.
        let oas_req = HttpRequest::new("GET", "/api/v1/openapi.json", "", Vec::new());
        let oas_resp = handle_unified_api(&repo, &ctx, &oas_req).unwrap();
        assert_eq!(oas_resp.status, 200);
        assert_eq!(
            String::from_utf8(oas_resp.body).unwrap(),
            crate::web::api::openapi_json_pretty(true)
        );

        // Unknown /api/v1/* and /repos/* return RFC 9457 application/problem+json 404 (never HTML).
        for unknown in ["/api/v1/does-not-exist", "/repos/acme/demo/does-not-exist"] {
            let req = HttpRequest::new("GET", unknown, "", Vec::new());
            let resp = handle_unified_api(&repo, &ctx, &req).expect("must return JSON 404");
            assert_eq!(resp.status, 404);
            assert_eq!(
                resp.content_type,
                crate::web::api::problem::PROBLEM_JSON_CONTENT_TYPE
            );
        }
    }

    #[test]
    fn e3b1_pat_scopes_expiry_and_rfc6750_errors() {
        let mut store = ForgeStore::default();
        store.users.push(UserAccount {
            username: "alice".into(),
            password_hash: "x".into(),
            role: "admin".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        let now = now_unix();
        store.pats.push(PatRecord {
            id: 1,
            username: "alice".into(),
            name: "ro".into(),
            token_hash: sha256_hex(b"arks_pat_ro"),
            prefix: "arks_pat_ro".into(),
            created_at: now,
            scopes: vec!["repo:read".into()],
            expires_at: Some(now + 3600),
            last_used_at: None,
        });
        store.pats.push(PatRecord {
            id: 2,
            username: "alice".into(),
            name: "expired".into(),
            token_hash: sha256_hex(b"arks_pat_exp"),
            prefix: "arks_pat_exp".into(),
            created_at: now - 7200,
            scopes: vec!["repo:write".into()],
            expires_at: Some(now - 10),
            last_used_at: None,
        });

        let mut ro_req = HttpRequest::new("POST", "/api/v1/issues", "", Vec::new());
        ro_req.authorization = Some("Bearer arks_pat_ro".into());
        let err = enforce_write_rbac(&store, &ro_req).unwrap_err();
        assert_eq!(err.status, 403);
        assert!(
            err.www_authenticate
                .as_deref()
                .unwrap_or("")
                .contains("error=\"insufficient_scope\"")
        );

        let mut exp_req = HttpRequest::new("POST", "/api/v1/issues", "", Vec::new());
        exp_req.authorization = Some("Bearer arks_pat_exp".into());
        let err2 = enforce_write_rbac(&store, &exp_req).unwrap_err();
        assert_eq!(err2.status, 401);
        assert!(
            err2.www_authenticate
                .as_deref()
                .unwrap_or("")
                .contains("error=\"invalid_token\"")
        );
    }

    #[test]
    fn e3b1_session_hardening_host_cookie_hashed_store_and_idle_expiry() {
        let mut https_req = HttpRequest::new("POST", "/login", "", Vec::new());
        https_req.forwarded_proto = Some("https".into());
        let hdr = session_cookie_header("tok123", &https_req, false);
        assert!(hdr.starts_with("__Host-arks_session=tok123;"));
        assert!(hdr.contains("; Secure"));

        let now = now_unix();
        let mut store = ForgeStore::default();
        store.users.push(UserAccount {
            username: "alice".into(),
            password_hash: "x".into(),
            role: "admin".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.sessions.push(SessionRecord {
            token: hash_session_token("raw_active"),
            username: "alice".into(),
            csrf_token: "csrf1".into(),
            expires_at: now + SESSION_ABS_SECS,
            last_seen_at: now - 60,
        });
        store.sessions.push(SessionRecord {
            token: hash_session_token("raw_idle"),
            username: "alice".into(),
            csrf_token: "csrf2".into(),
            expires_at: now + SESSION_ABS_SECS,
            last_seen_at: now - SESSION_IDLE_SECS - 10,
        });

        let mut active_req = HttpRequest::new("GET", "/", "", Vec::new());
        active_req.cookie = Some("__Host-arks_session=raw_active".into());
        assert_eq!(
            resolve_actor(&store, &active_req),
            Some(("alice".into(), "admin".into()))
        );

        let mut idle_req = HttpRequest::new("GET", "/", "", Vec::new());
        idle_req.cookie = Some("__Host-arks_session=raw_idle".into());
        assert_eq!(resolve_actor(&store, &idle_req), None);
    }

    #[test]
    fn e3b1_ssh_key_parity_fingerprint_and_rfc8628_device_flow() {
        let ed = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey alice@example.invalid";
        assert!(validate_openssh_public_key(ed).is_ok());
        let fp = ssh_key_fingerprint(ed).unwrap();
        assert!(fp.starts_with("SHA256:"));
        // Non-ed25519 keys are rejected for exact parity with ssh_serve.
        assert!(validate_openssh_public_key("ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQTest").is_err());

        let dir = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("objects")).unwrap();
        fs::create_dir_all(dir.path().join("refs/heads")).unwrap();
        fs::write(dir.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let repo = Repository::open(dir.path()).unwrap();
        let ctx = RepoContext::from_request(
            &repo,
            &HttpRequest::new("POST", "/login/device/code", "", Vec::new()),
            crate::web::core::ctx::MountPrefix::root(),
            ForgeStore::load_shared(repo.common_dir()),
            None,
        );
        let dc_resp = handle_device_code(&repo, &ctx);
        assert_eq!(dc_resp.status, 200);
        let dc: serde_json::Value = serde_json::from_slice(&dc_resp.body).unwrap();
        let code = dc["device_code"].as_str().unwrap();
        let user_code = dc["user_code"].as_str().unwrap();
        assert_eq!(dc["interval"], 5);

        // First poll -> 400 authorization_pending; immediate second poll -> 400 slow_down.
        let poll_req = HttpRequest::new(
            "POST",
            "/login/oauth/access_token",
            "",
            format!("device_code={code}").into_bytes(),
        );
        let p1 = handle_device_token(&repo, &poll_req);
        assert_eq!(p1.status, 400);
        assert!(String::from_utf8_lossy(&p1.body).contains("authorization_pending"));
        let p2 = handle_device_token(&repo, &poll_req);
        assert_eq!(p2.status, 400);
        assert!(String::from_utf8_lossy(&p2.body).contains("slow_down"));

        // Deny -> 400 access_denied.
        let deny_req = HttpRequest::new(
            "POST",
            "/login/device",
            "",
            format!("user_code={user_code}&action=deny").into_bytes(),
        );
        let deny_resp = handle_device_approve(&repo, &ctx, &deny_req);
        assert_eq!(deny_resp.status, 200);
        let p3 = handle_device_token(&repo, &poll_req);
        assert_eq!(p3.status, 400);
        assert!(String::from_utf8_lossy(&p3.body).contains("access_denied"));
    }
}
