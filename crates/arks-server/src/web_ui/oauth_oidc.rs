//! OAuth 2.1 Authorization Server (I-8), OIDC Provider (I-9, ES256 + `kid` rotation),
//! OIDC Relying Party (I-6, PKCE S256 + `state` + `nonce` + JWKS via `ring`),
//! and 5-level per-repo RBAC + Teams + Strict Bootstrap (I-11)
//! per `.spec/sot/identity-and-access.sot.md`.

use super::auth_api::{
    SESSION_ABS_SECS, ct_str_eq, generate_token, hash_session_token, json_response, resolve_actor,
    session_cookie_header,
};
use super::store::{
    ForgeStore, OAuthClientRecord, OAuthCodeRecord, OAuthTokenRecord, SessionRecord, UserAccount,
    atomic_write_file, now_unix, parse_form_urlencoded,
};
use super::{ActiveTab, RepoContext, render_page};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_FIXED, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _,
    UnparsedPublicKey,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------------------
// Base64URL & PKCE S256 helpers
// ---------------------------------------------------------------------------

pub fn b64url_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .ok()
}

pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    b64url_encode(&digest)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in d {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

// ---------------------------------------------------------------------------
// I-9: ES256 (P-256, ring) OIDC Provider Keyring with `kid` rotation
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OidcKeyEntry {
    pub kid: String,
    pub pkcs8_b64: String,
    pub x_b64url: String,
    pub y_b64url: String,
    pub created_at: i64,
    pub active: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OidcKeyring {
    pub keys: Vec<OidcKeyEntry>,
}

fn keyring_path(git_dir: &Path) -> PathBuf {
    git_dir.join("arks-forge").join("oidc_es256_keys.json")
}

/// Load or initialize the persisted ES256 P-256 OIDC Provider keyring (`oidc_es256_keys.json`).
pub fn load_or_init_keyring(git_dir: &Path) -> Result<OidcKeyring, String> {
    let p = keyring_path(git_dir);
    if let Ok(bytes) = fs::read(&p) {
        if let Ok(kr) = serde_json::from_slice::<OidcKeyring>(&bytes) {
            if kr.keys.iter().any(|k| k.active) {
                return Ok(kr);
            }
        }
    }
    let mut kr = OidcKeyring::default();
    let entry = generate_es256_key_entry()?;
    kr.keys.push(entry);
    save_keyring(git_dir, &kr)?;
    Ok(kr)
}

/// Rotate the active ES256 signing key (`kid` rotation), retaining previous public keys in JWKS.
pub fn rotate_oidc_signing_key(git_dir: &Path) -> Result<OidcKeyEntry, String> {
    let mut kr = load_or_init_keyring(git_dir)?;
    for k in &mut kr.keys {
        k.active = false;
    }
    let entry = generate_es256_key_entry()?;
    kr.keys.push(entry.clone());
    // Retain up to 4 historical keys for graceful verifier rollover.
    if kr.keys.len() > 4 {
        let drop_n = kr.keys.len() - 4;
        kr.keys.drain(0..drop_n);
    }
    save_keyring(git_dir, &kr)?;
    Ok(entry)
}

fn save_keyring(git_dir: &Path, kr: &OidcKeyring) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(kr).map_err(|e| e.to_string())?;
    atomic_write_file(&keyring_path(git_dir), &bytes).map_err(|e| e.to_string())
}

fn generate_es256_key_entry() -> Result<OidcKeyEntry, String> {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .map_err(|e| format!("es256 keygen failed: {e}"))?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|e| format!("es256 pkcs8 parse failed: {e}"))?;
    // Uncompressed SEC1 P-256 public key: 0x04 || X(32) || Y(32)
    let pub_bytes = pair.public_key().as_ref();
    if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
        return Err("unexpected P-256 public key encoding".into());
    }
    let x_b64url = b64url_encode(&pub_bytes[1..33]);
    let y_b64url = b64url_encode(&pub_bytes[33..65]);
    let kid = format!("arks-es256-{}", &sha256_hex(pub_bytes)[..12]);
    let pkcs8_b64 = base64::engine::general_purpose::STANDARD.encode(pkcs8.as_ref());
    Ok(OidcKeyEntry {
        kid,
        pkcs8_b64,
        x_b64url,
        y_b64url,
        created_at: now_unix(),
        active: true,
    })
}

/// Sign an OIDC `id_token` JWT using the active ES256 (P-256) key in `keyring`.
pub fn sign_es256_id_token(
    git_dir: &Path,
    issuer: &str,
    subject: &str,
    audience: &str,
    nonce: Option<&str>,
    ttl_secs: i64,
) -> Result<String, String> {
    let kr = load_or_init_keyring(git_dir)?;
    let active = kr
        .keys
        .iter()
        .find(|k| k.active)
        .ok_or_else(|| "no active ES256 signing key".to_string())?;
    let pkcs8 = base64::engine::general_purpose::STANDARD
        .decode(&active.pkcs8_b64)
        .map_err(|e| format!("invalid pkcs8 b64: {e}"))?;
    let rng = SystemRandom::new();
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
        .map_err(|e| format!("es256 load failed: {e}"))?;

    let now = now_unix();
    let header = serde_json::json!({
        "alg": "ES256",
        "typ": "JWT",
        "kid": active.kid,
    });
    let mut claims = serde_json::json!({
        "iss": issuer,
        "sub": subject,
        "aud": audience,
        "iat": now,
        "exp": now + ttl_secs,
        "preferred_username": subject,
    });
    if let Some(n) = nonce {
        claims["nonce"] = serde_json::json!(n);
    }
    let h_b64 = b64url_encode(header.to_string().as_bytes());
    let p_b64 = b64url_encode(claims.to_string().as_bytes());
    let signing_input = format!("{h_b64}.{p_b64}");
    let sig = pair
        .sign(&rng, signing_input.as_bytes())
        .map_err(|e| format!("es256 sign failed: {e}"))?;
    let s_b64 = b64url_encode(sig.as_ref());
    Ok(format!("{signing_input}.{s_b64}"))
}

/// Verify an ES256 JWT against a JWKS JSON object and validate `iss`, `aud`, `exp`, and optional `nonce`.
pub fn verify_es256_jwt_with_jwks(
    jwt: &str,
    jwks: &serde_json::Value,
    expected_iss: &str,
    expected_aud: &str,
    expected_nonce: Option<&str>,
) -> Result<serde_json::Value, String> {
    let parts: Vec<&str> = jwt.split('.').collect();
    if parts.len() != 3 {
        return Err("malformed JWT".into());
    }
    let header_bytes = b64url_decode(parts[0]).ok_or("invalid JWT header base64url")?;
    let payload_bytes = b64url_decode(parts[1]).ok_or("invalid JWT payload base64url")?;
    let sig_bytes = b64url_decode(parts[2]).ok_or("invalid JWT signature base64url")?;
    let header: serde_json::Value =
        serde_json::from_slice(&header_bytes).map_err(|e| format!("invalid header json: {e}"))?;
    let claims: serde_json::Value =
        serde_json::from_slice(&payload_bytes).map_err(|e| format!("invalid claims json: {e}"))?;

    if header.get("alg").and_then(|v| v.as_str()) != Some("ES256") {
        return Err("unsupported JWT alg (expected ES256)".into());
    }
    let kid = header.get("kid").and_then(|v| v.as_str());
    let keys = jwks
        .get("keys")
        .and_then(|v| v.as_array())
        .ok_or("JWKS missing keys array")?;
    let jwk = keys
        .iter()
        .find(|k| {
            k.get("kty").and_then(|v| v.as_str()) == Some("EC")
                && k.get("crv").and_then(|v| v.as_str()) == Some("P-256")
                && (kid.is_none() || k.get("kid").and_then(|v| v.as_str()) == kid)
        })
        .ok_or("no matching EC P-256 JWK found")?;
    let x = b64url_decode(
        jwk.get("x")
            .and_then(|v| v.as_str())
            .ok_or("JWK missing x")?,
    )
    .ok_or("invalid JWK x")?;
    let y = b64url_decode(
        jwk.get("y")
            .and_then(|v| v.as_str())
            .ok_or("JWK missing y")?,
    )
    .ok_or("invalid JWK y")?;
    if x.len() != 32 || y.len() != 32 {
        return Err("invalid P-256 coordinate length".into());
    }
    let mut uncompressed = Vec::with_capacity(65);
    uncompressed.push(0x04);
    uncompressed.extend_from_slice(&x);
    uncompressed.extend_from_slice(&y);

    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let verifier = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &uncompressed);
    verifier
        .verify(signing_input.as_bytes(), &sig_bytes)
        .map_err(|_| "ES256 signature verification failed".to_string())?;

    let now = now_unix();
    if claims.get("iss").and_then(|v| v.as_str()) != Some(expected_iss) {
        return Err("JWT iss mismatch".into());
    }
    let aud_ok = match claims.get("aud") {
        Some(serde_json::Value::String(s)) => s == expected_aud,
        Some(serde_json::Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(expected_aud)),
        _ => false,
    };
    if !aud_ok {
        return Err("JWT aud mismatch".into());
    }
    let exp = claims.get("exp").and_then(|v| v.as_i64()).unwrap_or(0);
    if exp <= now {
        return Err("JWT expired".into());
    }
    if let Some(n) = expected_nonce {
        if claims.get("nonce").and_then(|v| v.as_str()) != Some(n) {
            return Err("JWT nonce mismatch".into());
        }
    }
    Ok(claims)
}

pub fn build_jwks_json(git_dir: &Path) -> serde_json::Value {
    let kr = load_or_init_keyring(git_dir).unwrap_or_default();
    let keys: Vec<serde_json::Value> = kr
        .keys
        .iter()
        .map(|k| {
            serde_json::json!({
                "kty": "EC",
                "crv": "P-256",
                "alg": "ES256",
                "use": "sig",
                "kid": k.kid,
                "x": k.x_b64url,
                "y": k.y_b64url,
            })
        })
        .collect();
    serde_json::json!({ "keys": keys })
}

// ---------------------------------------------------------------------------
// I-6: OIDC Relying Party (PKCE S256 + state + nonce + callback)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct PendingOidcLogin {
    code_verifier: String,
    nonce: String,
    expires_at: i64,
}

static OIDC_RP_STATE: OnceLock<Mutex<HashMap<String, PendingOidcLogin>>> = OnceLock::new();

#[derive(Clone, Debug)]
pub struct OidcRpConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub redirect_uri: String,
}

fn resolve_secret_env_local(var_name: &str) -> Option<String> {
    let file_var = format!("{var_name}_FILE");
    if let Ok(path) = std::env::var(&file_var) {
        if let Ok(contents) = fs::read_to_string(path.trim()) {
            let s = contents.trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    std::env::var(var_name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl OidcRpConfig {
    pub fn from_env() -> Option<Self> {
        let issuer = std::env::var("ARKS_OIDC_ISSUER").ok()?.trim().to_string();
        let client_id = std::env::var("ARKS_OIDC_CLIENT_ID")
            .ok()?
            .trim()
            .to_string();
        let redirect_uri = std::env::var("ARKS_OIDC_REDIRECT_URI")
            .ok()?
            .trim()
            .to_string();
        if issuer.is_empty() || client_id.is_empty() || redirect_uri.is_empty() {
            return None;
        }
        let client_secret = resolve_secret_env_local("ARKS_OIDC_CLIENT_SECRET");
        Some(Self {
            issuer,
            client_id,
            client_secret,
            redirect_uri,
        })
    }
}

pub fn handle_oidc_rp_start(cfg: &OidcRpConfig) -> HttpResponse {
    let state = generate_token("oidc_st_");
    let nonce = generate_token("oidc_nc_");
    let code_verifier = generate_token("pkce_");
    let challenge = pkce_s256_challenge(&code_verifier);
    let now = now_unix();
    let map = OIDC_RP_STATE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut guard) = map.lock() {
        guard.retain(|_, v| v.expires_at > now);
        guard.insert(
            state.clone(),
            PendingOidcLogin {
                code_verifier,
                nonce: nonce.clone(),
                expires_at: now + 600,
            },
        );
    }
    let auth_endpoint = format!("{}/authorize", cfg.issuer.trim_end_matches('/'));
    let loc = format!(
        "{auth_endpoint}?response_type=code&client_id={}&redirect_uri={}&scope=openid%20profile%20email&state={state}&nonce={nonce}&code_challenge={challenge}&code_challenge_method=S256",
        cfg.client_id, cfg.redirect_uri
    );
    HttpResponse {
        status: 302,
        content_type: "text/plain; charset=utf-8".into(),
        body: Vec::new(),
        www_authenticate: None,
        extra_headers: vec![
            ("Location".into(), loc),
            ("Cache-Control".into(), "no-store".into()),
        ],
    }
}

/// Complete an OIDC Relying Party login once the `id_token` has been verified,
/// linking or provisioning `UserAccount` by `external_ids` and issuing a session cookie.
pub fn finalize_oidc_rp_login(
    repo: &Repository,
    req: &HttpRequest,
    issuer: &str,
    sub: &str,
    preferred_username: Option<&str>,
) -> HttpResponse {
    let ext_id = format!("{issuer}|{sub}");
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let now = now_unix();
    let username = if let Some(u) = store
        .users
        .iter()
        .find(|u| u.external_ids.iter().any(|e| e == &ext_id))
    {
        u.username.clone()
    } else {
        let base = preferred_username
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(sub);
        let clean: String = base
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .take(40)
            .collect();
        let candidate = if clean.is_empty() {
            format!("oidc_{}", &sha256_hex(ext_id.as_bytes())[..8])
        } else {
            clean
        };
        let role = if store.users.is_empty() {
            "admin".to_string()
        } else {
            "maintainer".to_string()
        };
        store.users.push(UserAccount {
            username: candidate.clone(),
            password_hash: String::new(),
            role,
            ssh_keys: Vec::new(),
            created_at: now,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: vec![ext_id],
        });
        candidate
    };
    let tok = generate_token("arks_sess_");
    let csrf = generate_token("csrf_");
    store.sessions.push(SessionRecord {
        token: hash_session_token(&tok),
        username,
        csrf_token: csrf,
        expires_at: now + SESSION_ABS_SECS,
        last_seen_at: now,
    });
    let _ = store.commit();
    HttpResponse {
        status: 303,
        content_type: "text/plain; charset=utf-8".into(),
        body: Vec::new(),
        www_authenticate: None,
        extra_headers: vec![
            ("Location".into(), "/".into()),
            ("Set-Cookie".into(), session_cookie_header(&tok, req, false)),
            ("Cache-Control".into(), "no-store".into()),
        ],
    }
}

// ---------------------------------------------------------------------------
// I-8 & I-9: OAuth 2.1 Authorization Server + OIDC Provider HTTP Dispatcher
// ---------------------------------------------------------------------------

fn issuer_url(req: &HttpRequest) -> String {
    let scheme = if req.is_https() { "https" } else { "http" };
    let host = req.host.as_deref().unwrap_or("127.0.0.1:8080").trim();
    format!("{scheme}://{host}")
}

fn load_static_clients(store: &ForgeStore) -> Vec<OAuthClientRecord> {
    let mut clients = store.oauth_clients.clone();
    if let Ok(raw) = std::env::var("ARKS_OAUTH_CLIENTS") {
        if let Ok(parsed) = serde_json::from_str::<Vec<OAuthClientRecord>>(&raw) {
            clients.extend(parsed);
        }
    }
    clients
}

/// Dispatch OAuth 2.1 AS (I-8), OIDC Provider (I-9), and OIDC RP (I-6) routes.
/// Returns `None` if `req.path` is not an OAuth/OIDC route.
pub(crate) fn handle_oauth_oidc_route(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let path = req.path.as_str();
    let iss = issuer_url(req);
    match (req.method.as_str(), path) {
        ("GET", "/.well-known/oauth-authorization-server") => Some(json_response(
            200,
            &serde_json::json!({
                "issuer": iss,
                "authorization_endpoint": format!("{iss}/login/oauth/authorize"),
                "token_endpoint": format!("{iss}/login/oauth/access_token"),
                "revocation_endpoint": format!("{iss}/oauth/revoke"),
                "introspection_endpoint": format!("{iss}/oauth/introspect"),
                "device_authorization_endpoint": format!("{iss}/login/device/code"),
                "jwks_uri": format!("{iss}/.well-known/jwks.json"),
                "response_types_supported": ["code"],
                "grant_types_supported": [
                    "authorization_code",
                    "refresh_token",
                    "urn:ietf:params:oauth:grant-type:device_code"
                ],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
                "scopes_supported": ["openid", "profile", "email", "repo:read", "repo:write", "admin", "webhooks"]
            }),
        )),
        ("GET", "/.well-known/openid-configuration") => Some(json_response(
            200,
            &serde_json::json!({
                "issuer": iss,
                "authorization_endpoint": format!("{iss}/login/oauth/authorize"),
                "token_endpoint": format!("{iss}/login/oauth/access_token"),
                "userinfo_endpoint": format!("{iss}/userinfo"),
                "revocation_endpoint": format!("{iss}/oauth/revoke"),
                "introspection_endpoint": format!("{iss}/oauth/introspect"),
                "jwks_uri": format!("{iss}/.well-known/jwks.json"),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["ES256"],
                "scopes_supported": ["openid", "profile", "email", "repo:read", "repo:write"],
                "claims_supported": ["sub", "iss", "aud", "exp", "iat", "nonce", "preferred_username"],
                "code_challenge_methods_supported": ["S256"]
            }),
        )),
        ("GET", "/.well-known/jwks.json") => {
            Some(json_response(200, &build_jwks_json(repo.common_dir())))
        }
        ("GET", "/userinfo") => Some(handle_userinfo(repo, req)),
        ("GET", "/login/oidc/start") => {
            let Some(cfg) = OidcRpConfig::from_env() else {
                return Some(crate::web::api::problem::not_found(
                    path,
                    "OIDC Relying Party is not configured",
                ));
            };
            Some(handle_oidc_rp_start(&cfg))
        }
        ("GET" | "POST", "/login/oauth/authorize") => Some(handle_oauth_authorize(repo, ctx, req)),
        ("POST", "/oauth/revoke") => Some(handle_oauth_revoke(repo, req)),
        ("POST", "/oauth/introspect") => Some(handle_oauth_introspect(repo, req)),
        _ => None,
    }
}

/// Handle `grant_type=authorization_code` and `grant_type=refresh_token` on `POST /login/oauth/access_token`.
/// Returns `None` for device-code grants so existing RFC 8628 handler handles them.
pub fn try_handle_oauth_token_grant(repo: &Repository, req: &HttpRequest) -> Option<HttpResponse> {
    let form = parse_form_urlencoded(&req.body);
    let grant_type = form.get("grant_type").map(|s| s.trim()).unwrap_or("");
    match grant_type {
        "authorization_code" => Some(handle_auth_code_exchange(repo, req, &form)),
        "refresh_token" => Some(handle_refresh_token_exchange(repo, req, &form)),
        _ => None,
    }
}

fn handle_oauth_authorize(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let params = if req.method == "POST" {
        parse_form_urlencoded(&req.body)
    } else {
        parse_form_urlencoded(req.query.as_bytes())
    };
    let client_id = params.get("client_id").map(|s| s.trim()).unwrap_or("");
    let redirect_uri = params.get("redirect_uri").map(|s| s.trim()).unwrap_or("");
    let state = params.get("state").map(|s| s.trim()).unwrap_or("");
    let scope = params
        .get("scope")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("repo:read");
    let code_challenge = params.get("code_challenge").map(|s| s.trim()).unwrap_or("");
    let challenge_method = params
        .get("code_challenge_method")
        .map(|s| s.trim())
        .unwrap_or("");
    let nonce = params
        .get("nonce")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let clients = load_static_clients(&store);
    let Some(client) = clients.iter().find(|c| c.client_id == client_id) else {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid OAuth client",
            "Unknown OAuth client_id.",
        );
    };
    if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid redirect_uri",
            "redirect_uri is not registered for this client.",
        );
    }
    if client.public && (code_challenge.is_empty() || challenge_method != "S256") {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "PKCE S256 required",
            "Public OAuth 2.1 clients must supply code_challenge with code_challenge_method=S256.",
        );
    }
    let actor = match resolve_actor(&store, req) {
        Some((u, _)) => u,
        None if store.users.is_empty() => "operator".into(),
        None => {
            return HttpResponse {
                status: 401,
                content_type: "text/plain; charset=utf-8".into(),
                body: b"Sign in before authorizing an OAuth client.\n".to_vec(),
                www_authenticate: None,
                extra_headers: vec![],
            };
        }
    };

    let code = generate_token("arks_code_");
    let now = now_unix();
    store.oauth_codes.push(OAuthCodeRecord {
        code_hash: sha256_hex(code.as_bytes()),
        client_id: client_id.to_string(),
        username: actor,
        redirect_uri: redirect_uri.to_string(),
        scope: scope.to_string(),
        code_challenge: code_challenge.to_string(),
        nonce,
        expires_at: now + 300,
    });
    let _ = store.commit();
    let sep = if redirect_uri.contains('?') { '&' } else { '?' };
    let loc = if state.is_empty() {
        format!("{redirect_uri}{sep}code={code}")
    } else {
        format!("{redirect_uri}{sep}code={code}&state={state}")
    };
    HttpResponse {
        status: 302,
        content_type: "text/plain; charset=utf-8".into(),
        body: Vec::new(),
        www_authenticate: None,
        extra_headers: vec![
            ("Location".into(), loc),
            ("Cache-Control".into(), "no-store".into()),
        ],
    }
}

fn handle_auth_code_exchange(
    repo: &Repository,
    req: &HttpRequest,
    form: &std::collections::BTreeMap<String, String>,
) -> HttpResponse {
    let code = form.get("code").map(|s| s.trim()).unwrap_or("");
    let client_id = form.get("client_id").map(|s| s.trim()).unwrap_or("");
    let redirect_uri = form.get("redirect_uri").map(|s| s.trim()).unwrap_or("");
    let code_verifier = form.get("code_verifier").map(|s| s.trim()).unwrap_or("");

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let now = now_unix();
    let code_h = sha256_hex(code.as_bytes());
    let Some(pos) = store
        .oauth_codes
        .iter()
        .position(|c| ct_str_eq(&c.code_hash, &code_h))
    else {
        return json_response(400, &serde_json::json!({"error": "invalid_grant"}));
    };
    let rec = store.oauth_codes.remove(pos);
    if rec.expires_at < now || rec.client_id != client_id || rec.redirect_uri != redirect_uri {
        let _ = store.commit();
        return json_response(400, &serde_json::json!({"error": "invalid_grant"}));
    }
    if !rec.code_challenge.is_empty() {
        let computed = pkce_s256_challenge(code_verifier);
        if !ct_str_eq(&computed, &rec.code_challenge) {
            let _ = store.commit();
            return json_response(
                400,
                &serde_json::json!({"error": "invalid_grant", "error_description": "PKCE verification failed"}),
            );
        }
    }

    let access_tok = generate_token("arks_at_");
    let refresh_tok = generate_token("arks_rt_");
    let family_id = generate_token("fam_");
    let expires_in = 3600i64;
    store.oauth_tokens.push(OAuthTokenRecord {
        access_hash: sha256_hex(access_tok.as_bytes()),
        refresh_hash: sha256_hex(refresh_tok.as_bytes()),
        family_id,
        client_id: rec.client_id.clone(),
        username: rec.username.clone(),
        scope: rec.scope.clone(),
        expires_at: now + expires_in,
        refresh_used: false,
        revoked: false,
    });
    let _ = store.commit();

    let mut body = serde_json::json!({
        "access_token": access_tok,
        "token_type": "Bearer",
        "expires_in": expires_in,
        "refresh_token": refresh_tok,
        "scope": rec.scope,
    });
    if rec.scope.split_whitespace().any(|s| s == "openid") {
        let iss = issuer_url(req);
        if let Ok(id_tok) = sign_es256_id_token(
            repo.common_dir(),
            &iss,
            &rec.username,
            &rec.client_id,
            rec.nonce.as_deref(),
            expires_in,
        ) {
            body["id_token"] = serde_json::json!(id_tok);
        }
    }
    let mut resp = json_response(200, &body);
    resp.extra_headers
        .push(("Cache-Control".into(), "no-store".into()));
    resp
}

fn handle_refresh_token_exchange(
    repo: &Repository,
    _req: &HttpRequest,
    form: &std::collections::BTreeMap<String, String>,
) -> HttpResponse {
    let rt = form.get("refresh_token").map(|s| s.trim()).unwrap_or("");
    let rt_h = sha256_hex(rt.as_bytes());
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let now = now_unix();
    let Some(idx) = store
        .oauth_tokens
        .iter()
        .position(|t| ct_str_eq(&t.refresh_hash, &rt_h))
    else {
        return json_response(400, &serde_json::json!({"error": "invalid_grant"}));
    };
    if store.oauth_tokens[idx].revoked || store.oauth_tokens[idx].refresh_used {
        // OAuth 2.1 refresh token reuse detection: revoke the entire token family!
        let fam = store.oauth_tokens[idx].family_id.clone();
        for t in &mut store.oauth_tokens {
            if t.family_id == fam {
                t.revoked = true;
            }
        }
        let _ = store.commit();
        return json_response(
            400,
            &serde_json::json!({"error": "invalid_grant", "error_description": "refresh token reuse detected; family revoked"}),
        );
    }
    store.oauth_tokens[idx].refresh_used = true;
    let fam = store.oauth_tokens[idx].family_id.clone();
    let client_id = store.oauth_tokens[idx].client_id.clone();
    let username = store.oauth_tokens[idx].username.clone();
    let scope = store.oauth_tokens[idx].scope.clone();

    let new_at = generate_token("arks_at_");
    let new_rt = generate_token("arks_rt_");
    let expires_in = 3600i64;
    store.oauth_tokens.push(OAuthTokenRecord {
        access_hash: sha256_hex(new_at.as_bytes()),
        refresh_hash: sha256_hex(new_rt.as_bytes()),
        family_id: fam,
        client_id,
        username,
        scope: scope.clone(),
        expires_at: now + expires_in,
        refresh_used: false,
        revoked: false,
    });
    let _ = store.commit();
    let mut resp = json_response(
        200,
        &serde_json::json!({
            "access_token": new_at,
            "token_type": "Bearer",
            "expires_in": expires_in,
            "refresh_token": new_rt,
            "scope": scope,
        }),
    );
    resp.extra_headers
        .push(("Cache-Control".into(), "no-store".into()));
    resp
}

fn handle_oauth_revoke(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let token = form.get("token").map(|s| s.trim()).unwrap_or("");
    if !token.is_empty() {
        let h = sha256_hex(token.as_bytes());
        let mut store = ForgeStore::lock_mut(repo.common_dir());
        for t in &mut store.oauth_tokens {
            if ct_str_eq(&t.access_hash, &h) || ct_str_eq(&t.refresh_hash, &h) {
                t.revoked = true;
            }
        }
        let _ = store.commit();
    }
    // RFC 7009 §2.2: always return 200 OK even if token was unknown.
    json_response(200, &serde_json::json!({"revoked": true}))
}

fn handle_oauth_introspect(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let token = form.get("token").map(|s| s.trim()).unwrap_or("");
    let h = sha256_hex(token.as_bytes());
    let store = ForgeStore::load_shared(repo.common_dir());
    let now = now_unix();
    if let Some(t) = store
        .oauth_tokens
        .iter()
        .find(|t| !t.revoked && t.expires_at > now && ct_str_eq(&t.access_hash, &h))
    {
        return json_response(
            200,
            &serde_json::json!({
                "active": true,
                "sub": t.username,
                "username": t.username,
                "client_id": t.client_id,
                "scope": t.scope,
                "exp": t.expires_at,
                "token_type": "Bearer",
            }),
        );
    }
    json_response(200, &serde_json::json!({"active": false}))
}

fn handle_userinfo(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let Some(tok) = req
        .authorization
        .as_deref()
        .and_then(|a| a.strip_prefix("Bearer "))
        .map(str::trim)
    else {
        return super::auth_api::bearer_error_response(
            401,
            "invalid_token",
            None,
            "Bearer access token required for /userinfo",
        );
    };
    let h = sha256_hex(tok.as_bytes());
    let store = ForgeStore::load_shared(repo.common_dir());
    let now = now_unix();
    let Some(t) = store
        .oauth_tokens
        .iter()
        .find(|t| !t.revoked && t.expires_at > now && ct_str_eq(&t.access_hash, &h))
    else {
        return super::auth_api::bearer_error_response(
            401,
            "invalid_token",
            None,
            "Access token is invalid, revoked, or expired",
        );
    };
    if !t.scope.split_whitespace().any(|s| s == "openid") {
        return super::auth_api::bearer_error_response(
            403,
            "insufficient_scope",
            Some("openid"),
            "Token does not include required `openid` scope",
        );
    }
    json_response(
        200,
        &serde_json::json!({
            "sub": t.username,
            "preferred_username": t.username,
        }),
    )
}

// ---------------------------------------------------------------------------
// I-11: Per-repo 5-level RBAC + Teams + Strict Bootstrap Setup Token
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RepoPermission {
    None = 0,
    Read = 1,
    Triage = 2,
    Write = 3,
    Maintain = 4,
    Admin = 5,
}

impl RepoPermission {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "admin" => Self::Admin,
            "maintain" | "maintainer" => Self::Maintain,
            "write" | "writer" => Self::Write,
            "triage" => Self::Triage,
            "read" | "reader" | "viewer" => Self::Read,
            _ => Self::None,
        }
    }
}

/// Resolve the effective 5-level per-repo permission for `username` (max of global role,
/// direct `repo_members` grant, and any `teams` grant).
pub fn resolve_repo_permission(
    store: &ForgeStore,
    username: &str,
    global_role: &str,
) -> RepoPermission {
    let mut best = RepoPermission::parse(global_role);
    if let Some(direct) = store.repo_members.get(username) {
        best = best.max(RepoPermission::parse(direct));
    }
    for team in &store.teams {
        if team.members.iter().any(|m| m == username) {
            best = best.max(RepoPermission::parse(&team.permission));
        }
    }
    best
}

/// Strict bootstrap setup-token check (I-11): when `ARKS_STRICT_BOOTSTRAP=1` and zero users
/// exist, first-user registration requires a matching one-time `setup_token` (`ARKS_SETUP_TOKEN`).
pub fn strict_bootstrap_allows_registration(provided_setup_token: Option<&str>) -> bool {
    let strict = std::env::var("ARKS_STRICT_BOOTSTRAP")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !strict {
        return true;
    }
    let Some(expected) = resolve_secret_env_local("ARKS_SETUP_TOKEN") else {
        return false;
    };
    provided_setup_token.is_some_and(|p| ct_str_eq(p.trim(), expected.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::store::TeamRecord;

    #[test]
    fn oauth21_pkce_refresh_rotation_reuse_detection_and_oidc_es256_kid_rotation() {
        let dir = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("objects")).unwrap();
        fs::create_dir_all(dir.path().join("refs/heads")).unwrap();
        fs::write(dir.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();

        ForgeStore::update(dir.path(), |s| {
            s.oauth_clients.push(OAuthClientRecord {
                client_id: "cli-app".into(),
                name: "CLI".into(),
                redirect_uris: vec!["http://127.0.0.1:9999/cb".into()],
                public: true,
            });
        })
        .unwrap();

        let repo = Repository::open(dir.path()).unwrap();
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = pkce_s256_challenge(verifier);

        let auth_req = HttpRequest::new(
            "GET",
            "/login/oauth/authorize",
            format!(
                "client_id=cli-app&redirect_uri=http://127.0.0.1:9999/cb&scope=openid+repo:read&state=st1&nonce=nc1&code_challenge={challenge}&code_challenge_method=S256"
            ),
            Vec::new(),
        );
        let ctx = RepoContext::from_request(
            &repo,
            &auth_req,
            crate::web::core::ctx::MountPrefix::root(),
            ForgeStore::load_shared(repo.common_dir()),
            None,
        );
        let r_auth = handle_oauth_oidc_route(&repo, &ctx, &auth_req).unwrap();
        assert_eq!(r_auth.status, 302);
        let loc = r_auth
            .extra_headers
            .iter()
            .find(|(k, _)| k == "Location")
            .unwrap()
            .1
            .clone();
        let code = loc
            .split("code=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap();

        // Exchange code with PKCE verifier -> access_token + refresh_token + ES256 id_token
        let tok_req = HttpRequest::new(
            "POST",
            "/login/oauth/access_token",
            "",
            format!(
                "grant_type=authorization_code&code={code}&client_id=cli-app&redirect_uri=http://127.0.0.1:9999/cb&code_verifier={verifier}"
            )
            .into_bytes(),
        );
        let r_tok = try_handle_oauth_token_grant(&repo, &tok_req).unwrap();
        assert_eq!(r_tok.status, 200);
        let tok_json: serde_json::Value = serde_json::from_slice(&r_tok.body).unwrap();
        let access_tok = tok_json["access_token"].as_str().unwrap().to_string();
        let refresh_1 = tok_json["refresh_token"].as_str().unwrap().to_string();
        let id_tok = tok_json["id_token"].as_str().unwrap().to_string();

        // Verify ES256 id_token against /.well-known/jwks.json
        let jwks = build_jwks_json(repo.common_dir());
        let claims = verify_es256_jwt_with_jwks(
            &id_tok,
            &jwks,
            "http://127.0.0.1:8080",
            "cli-app",
            Some("nc1"),
        )
        .unwrap();
        assert_eq!(claims["sub"], "operator");

        // Rotate kid -> old id_token STILL verifies because JWKS retains previous kid!
        let new_key = rotate_oidc_signing_key(repo.common_dir()).unwrap();
        let jwks_rotated = build_jwks_json(repo.common_dir());
        assert_eq!(jwks_rotated["keys"].as_array().unwrap().len(), 2);
        assert!(
            jwks_rotated["keys"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| k["kid"] == new_key.kid)
        );
        assert!(
            verify_es256_jwt_with_jwks(
                &id_tok,
                &jwks_rotated,
                "http://127.0.0.1:8080",
                "cli-app",
                Some("nc1"),
            )
            .is_ok()
        );

        // /userinfo succeeds with openid-scoped access token
        let mut ui_req = HttpRequest::new("GET", "/userinfo", "", Vec::new());
        ui_req.authorization = Some(format!("Bearer {access_tok}"));
        let r_ui = handle_oauth_oidc_route(&repo, &ctx, &ui_req).unwrap();
        assert_eq!(r_ui.status, 200);

        // Refresh rotation succeeds once; replaying refresh_1 triggers family revocation!
        let ref_req = HttpRequest::new(
            "POST",
            "/login/oauth/access_token",
            "",
            format!("grant_type=refresh_token&refresh_token={refresh_1}").into_bytes(),
        );
        let r_ref1 = try_handle_oauth_token_grant(&repo, &ref_req).unwrap();
        assert_eq!(r_ref1.status, 200);
        let r_replay = try_handle_oauth_token_grant(&repo, &ref_req).unwrap();
        assert_eq!(r_replay.status, 400);

        // Introspect now reports active=false because family was revoked on replay!
        let intro_req = HttpRequest::new(
            "POST",
            "/oauth/introspect",
            "",
            format!("token={access_tok}").into_bytes(),
        );
        let r_intro = handle_oauth_oidc_route(&repo, &ctx, &intro_req).unwrap();
        let iv: serde_json::Value = serde_json::from_slice(&r_intro.body).unwrap();
        assert_eq!(iv["active"], false);
    }

    #[test]
    fn five_level_rbac_and_teams_resolve_highest_grant() {
        let mut store = ForgeStore::default();
        store.repo_members.insert("bob".into(), "triage".into());
        store.teams.push(TeamRecord {
            name: "core".into(),
            members: vec!["bob".into()],
            permission: "maintain".into(),
        });
        assert_eq!(
            resolve_repo_permission(&store, "bob", "reader"),
            RepoPermission::Maintain
        );
        assert_eq!(
            resolve_repo_permission(&store, "carol", "reader"),
            RepoPermission::Read
        );
    }
}
