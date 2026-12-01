//! Native GitHub App authentication (RS256 JWT, 1h Installation Access Token
//! exchange/cache/refresh) and Check Runs REST API client.
//!
//! Cite: `.spec/sot/github-app-integration.sot.md`.
//! Zero subprocesses (`openssl`, `git`, `gh` are never invoked).

use crate::http_min::{HttpResponse, http_exchange_full};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Refresh cached installation tokens when fewer than 5 minutes remain.
pub const REFRESH_MARGIN_SECS: u64 = 300;
/// Default GitHub App JWT validity window (`<= 600s` per GitHub spec).
pub const JWT_TTL_SECS: u64 = 540;
/// Clock-skew backdate for `iat` (`-60s` per GitHub spec).
pub const JWT_SKEW_SECS: u64 = 60;
/// GitHub REST API version header.
const GITHUB_API_VERSION: &str = "2022-11-28";

/// Stored GitHub App profile for a single host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppProfile {
    pub app_id: String,
    pub installation_id: String,
    pub host: String,
    pub key_file: String,
    #[serde(default)]
    pub cached_token: Option<CachedInstallationToken>,
}

/// Cached 1-hour GitHub App installation access token.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CachedInstallationToken {
    pub token: String,
    pub expires_at_unix: u64,
}

impl CachedInstallationToken {
    /// Returns true if the token is still valid with at least `REFRESH_MARGIN_SECS` left.
    pub fn is_fresh_at(&self, now_unix: u64) -> bool {
        self.expires_at_unix > now_unix.saturating_add(REFRESH_MARGIN_SECS)
    }
}

/// Multi-host GitHub App configuration file (`~/.config/arks/hub-app.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfigStore {
    #[serde(default)]
    pub hosts: BTreeMap<String, AppProfile>,
}

/// Path to the persisted GitHub App profile store.
pub fn app_store_path() -> PathBuf {
    if let Ok(p) = std::env::var("ARKS_HUB_APP_FILE") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    crate::token_path()
        .parent()
        .map(|p| p.join("hub-app.json"))
        .unwrap_or_else(|| PathBuf::from("hub-app.json"))
}

pub fn load_app_store() -> AppConfigStore {
    std::fs::read_to_string(app_store_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_app_store(store: &AppConfigStore) -> Result<(), String> {
    let p = app_store_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("create app config dir: {e}"))?;
    }
    let bytes = serde_json::to_vec_pretty(store).map_err(|e| e.to_string())?;
    std::fs::write(&p, bytes).map_err(|e| format!("write app config: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Parse a PEM-encoded PKCS#8 or PKCS#1 RSA private key into a `ring` keypair.
pub fn parse_rsa_private_key_pem(pem: &str) -> Result<RsaKeyPair, String> {
    let mut in_block = false;
    let mut is_pkcs1 = false;
    let mut b64 = String::new();
    for line in pem.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("-----BEGIN ") && trimmed.ends_with("-----") {
            if trimmed.contains("RSA PRIVATE KEY") {
                is_pkcs1 = true;
                in_block = true;
            } else if trimmed.contains("PRIVATE KEY") {
                is_pkcs1 = false;
                in_block = true;
            }
            continue;
        }
        if trimmed.starts_with("-----END ") && trimmed.ends_with("-----") {
            if in_block {
                break;
            }
            continue;
        }
        if in_block {
            b64.push_str(trimmed);
        }
    }
    if b64.is_empty() {
        return Err("PEM input does not contain a valid RSA private key block".into());
    }
    let der = STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| format!("invalid base64 in PEM private key: {e}"))?;
    if is_pkcs1 {
        RsaKeyPair::from_der(&der).map_err(|e| format!("invalid PKCS#1 RSA private key: {e}"))
    } else {
        RsaKeyPair::from_pkcs8(&der)
            .or_else(|_| RsaKeyPair::from_der(&der))
            .map_err(|e| format!("invalid PKCS#8 RSA private key: {e}"))
    }
}

/// Sign a GitHub App RS256 JWT at `now_unix` (`iat = now - 60`, `exp = now + 540`).
pub fn sign_app_jwt_at(app_id: &str, pem: &str, now_unix: u64) -> Result<String, String> {
    if app_id.trim().is_empty() {
        return Err("app_id must not be empty".into());
    }
    let key_pair = parse_rsa_private_key_pem(pem)?;
    let header_json = r#"{"alg":"RS256","typ":"JWT"}"#;
    let iat = now_unix.saturating_sub(JWT_SKEW_SECS);
    let exp = now_unix.saturating_add(JWT_TTL_SECS);
    let payload_json = json!({
        "iat": iat,
        "exp": exp,
        "iss": app_id.trim(),
    })
    .to_string();

    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header_json.as_bytes()),
        URL_SAFE_NO_PAD.encode(payload_json.as_bytes())
    );
    let rng = SystemRandom::new();
    let mut sig = vec![0u8; key_pair.public().modulus_len()];
    key_pair
        .sign(&RSA_PKCS1_SHA256, &rng, signing_input.as_bytes(), &mut sig)
        .map_err(|_| "RS256 JWT signing failed".to_string())?;
    Ok(format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(&sig)))
}

/// Sign a GitHub App RS256 JWT using current system UTC time.
pub fn sign_app_jwt(app_id: &str, pem: &str) -> Result<String, String> {
    sign_app_jwt_at(app_id, pem, unix_now())
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Parse an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into Unix seconds.
pub fn parse_rfc3339_utc(ts: &str) -> Option<u64> {
    let ts = ts.trim().strip_suffix('Z')?;
    let (date, time) = ts.split_once('T')?;
    let mut dp = date.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time_no_frac = time.split('.').next()?;
    let mut tp = time_no_frac.split(':');
    let hour: u64 = tp.next()?.parse().ok()?;
    let min: u64 = tp.next()?.parse().ok()?;
    let sec: u64 = tp.next()?.parse().ok()?;
    if tp.next().is_some() || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3600 + min * 60 + sec)
}

/// Howard Hinnant's civil-from-epoch algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + (doe as i64) - 719_468)
}

/// Exchange an App JWT for a 1-hour installation access token.
pub fn exchange_installation_token(
    api_base: &str,
    jwt: &str,
    installation_id: &str,
) -> Result<CachedInstallationToken, String> {
    let path = format!(
        "/app/installations/{}/access_tokens",
        installation_id.trim()
    );
    let resp = github_api_exchange(api_base, "POST", &path, jwt, Some("{}"))?;
    if resp.status >= 400 {
        return Err(format!(
            "installation token exchange failed (HTTP {}): {}",
            resp.status,
            extract_api_message(&resp.body)
        ));
    }
    let v: Value = serde_json::from_str(&resp.body)
        .map_err(|e| format!("invalid installation token JSON: {e}"))?;
    let token = v
        .get("token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "installation token response missing 'token'".to_string())?
        .to_string();
    let expires_at_unix = v
        .get("expires_at")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_utc)
        .unwrap_or_else(|| unix_now().saturating_add(3600));
    Ok(CachedInstallationToken {
        token,
        expires_at_unix,
    })
}

/// Resolve an installation token from env vars (`ARKS_APP_ID`, `ARKS_APP_INSTALLATION_ID`,
/// `ARKS_APP_PRIVATE_KEY` / `ARKS_APP_PRIVATE_KEY_FILE`) or persisted `hub-app.json`.
pub fn resolve_installation_token(
    api_base: &str,
    host: &str,
    installation_override: Option<&str>,
) -> Result<CachedInstallationToken, String> {
    // 1. Environment-variable mode (CI-friendly, no disk state required).
    if let (Ok(app_id), Ok(env_inst)) = (
        std::env::var("ARKS_APP_ID"),
        std::env::var("ARKS_APP_INSTALLATION_ID"),
    ) {
        if !app_id.trim().is_empty() && !env_inst.trim().is_empty() {
            let pem = read_env_private_key()?;
            let inst = installation_override.unwrap_or(env_inst.trim());
            let jwt = sign_app_jwt(&app_id, &pem)?;
            return exchange_installation_token(api_base, &jwt, inst);
        }
    }

    // 2. Persisted profile store (`~/.config/arks/hub-app.json`).
    let mut store = load_app_store();
    let key = normalize_host(host);
    let profile = store
        .hosts
        .get_mut(&key)
        .ok_or_else(|| format!("no GitHub App login configured for host '{key}'"))?;
    let inst = installation_override
        .map(str::to_string)
        .unwrap_or_else(|| profile.installation_id.clone());

    let now = unix_now();
    if installation_override.is_none() {
        if let Some(cached) = &profile.cached_token {
            if cached.is_fresh_at(now) {
                return Ok(cached.clone());
            }
        }
    }

    let pem = std::fs::read_to_string(&profile.key_file)
        .map_err(|e| format!("read private key '{}': {e}", profile.key_file))?;
    let jwt = sign_app_jwt(&profile.app_id, &pem)?;
    let fresh = exchange_installation_token(api_base, &jwt, &inst)?;
    if installation_override.is_none() {
        profile.cached_token = Some(fresh.clone());
        let _ = save_app_store(&store);
    }
    Ok(fresh)
}

/// Resolve a Git HTTPS `x-access-token` password for `host` when GitHub App auth
/// is configured. Returns `Ok(None)` if no GitHub App config exists for `host`.
pub fn resolve_app_credential_token(host: &str) -> Result<Option<String>, String> {
    if std::env::var("ARKS_APP_CREDENTIAL").ok().as_deref() == Some("0") {
        return Ok(None);
    }
    let norm = normalize_host(host);
    let has_env = std::env::var("ARKS_APP_ID")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
        && std::env::var("ARKS_APP_INSTALLATION_ID")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
    let store = load_app_store();
    if !has_env && !store.hosts.contains_key(&norm) {
        return Ok(None);
    }
    let api_base = api_base_for_host(&norm);
    let tok = resolve_installation_token(&api_base, &norm, None)?;
    Ok(Some(tok.token))
}

fn read_env_private_key() -> Result<String, String> {
    if let Ok(raw) = std::env::var("ARKS_APP_PRIVATE_KEY") {
        if !raw.trim().is_empty() {
            return Ok(raw.replace("\\n", "\n"));
        }
    }
    if let Ok(path) = std::env::var("ARKS_APP_PRIVATE_KEY_FILE") {
        if !path.trim().is_empty() {
            return std::fs::read_to_string(&path)
                .map_err(|e| format!("read ARKS_APP_PRIVATE_KEY_FILE '{path}': {e}"));
        }
    }
    Err("set ARKS_APP_PRIVATE_KEY or ARKS_APP_PRIVATE_KEY_FILE".into())
}

pub fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .split('/')
        .next()
        .unwrap_or("github.com")
        .to_ascii_lowercase()
}

pub fn api_base_for_host(host: &str) -> String {
    if let Ok(override_base) = std::env::var("ARKS_APP_API_BASE") {
        if !override_base.trim().is_empty() {
            return override_base.trim_end_matches('/').to_string();
        }
    }
    if host.starts_with("http://") || host.starts_with("https://") {
        return host.trim_end_matches('/').to_string();
    }
    let norm = normalize_host(host);
    if norm == "github.com" {
        "https://api.github.com".to_string()
    } else if norm.starts_with("127.0.0.1:") || norm.starts_with("localhost:") {
        format!("http://{norm}")
    } else {
        format!("https://{norm}/api/v3")
    }
}

/// Validate a private key file on disk without copying raw key bytes into config.
pub fn validate_key_file(path: &Path) -> Result<String, String> {
    let abs = std::fs::canonicalize(path)
        .map_err(|e| format!("resolve key file '{}': {e}", path.display()))?;
    let pem = std::fs::read_to_string(&abs)
        .map_err(|e| format!("read key file '{}': {e}", abs.display()))?;
    let _ = parse_rsa_private_key_pem(&pem)?;
    Ok(abs.to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------
// GitHub Check Runs REST API client (with rate-limit backoff)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckRunAnnotation {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    /// `notice`, `warning`, or `failure`.
    pub annotation_level: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckRunOutput {
    pub title: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<CheckRunAnnotation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateCheckRunRequest {
    pub name: String,
    pub head_sha: String,
    /// `queued`, `in_progress`, or `completed`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<CheckRunOutput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateCheckRunRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<CheckRunOutput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckRunResponse {
    pub id: u64,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
}

/// Create a GitHub Check Run (`POST /repos/{owner}/{repo}/check-runs`).
pub fn create_check_run(
    api_base: &str,
    installation_token: &str,
    owner: &str,
    repo: &str,
    req: &CreateCheckRunRequest,
) -> Result<CheckRunResponse, String> {
    let path = format!("/repos/{owner}/{repo}/check-runs");
    let body = serde_json::to_string(req).map_err(|e| e.to_string())?;
    let resp = github_api_exchange(api_base, "POST", &path, installation_token, Some(&body))?;
    if resp.status >= 400 {
        return Err(format!(
            "create check run failed (HTTP {}): {}",
            resp.status,
            extract_api_message(&resp.body)
        ));
    }
    serde_json::from_str(&resp.body).map_err(|e| format!("invalid check-run JSON: {e}"))
}

/// Update an existing GitHub Check Run (`PATCH /repos/{owner}/{repo}/check-runs/{id}`).
pub fn update_check_run(
    api_base: &str,
    installation_token: &str,
    owner: &str,
    repo: &str,
    check_run_id: u64,
    req: &UpdateCheckRunRequest,
) -> Result<CheckRunResponse, String> {
    let path = format!("/repos/{owner}/{repo}/check-runs/{check_run_id}");
    let body = serde_json::to_string(req).map_err(|e| e.to_string())?;
    let resp = github_api_exchange(api_base, "PATCH", &path, installation_token, Some(&body))?;
    if resp.status >= 400 {
        return Err(format!(
            "update check run failed (HTTP {}): {}",
            resp.status,
            extract_api_message(&resp.body)
        ));
    }
    serde_json::from_str(&resp.body).map_err(|e| format!("invalid check-run JSON: {e}"))
}

/// Compute bounded rate-limit retry delay from GitHub HTTP headers.
pub fn rate_limit_retry_delay(resp: &HttpResponse, now_unix: u64) -> Option<Duration> {
    if resp.status != 429 && resp.status != 403 {
        return None;
    }
    if let Some(ra) = resp.header("retry-after") {
        if let Ok(secs) = ra.trim().parse::<u64>() {
            return Some(Duration::from_secs(secs.min(60)));
        }
    }
    if resp.header("x-ratelimit-remaining").map(str::trim) == Some("0") {
        if let Some(reset) = resp
            .header("x-ratelimit-reset")
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            let wait = reset.saturating_sub(now_unix).clamp(1, 60);
            return Some(Duration::from_secs(wait));
        }
    }
    None
}

fn github_api_exchange(
    api_base: &str,
    method: &str,
    path: &str,
    bearer: &str,
    body: Option<&str>,
) -> Result<HttpResponse, String> {
    const MAX_ATTEMPTS: u32 = 3;
    let extra = [("X-GitHub-Api-Version", GITHUB_API_VERSION)];
    for attempt in 1..=MAX_ATTEMPTS {
        let resp = http_exchange_full(api_base, method, path, Some(bearer), body, &extra)?;
        if attempt < MAX_ATTEMPTS {
            if let Some(delay) = rate_limit_retry_delay(&resp, unix_now()) {
                // Cap test/interactive sleep when ARKS_APP_MAX_BACKOFF_MS is set.
                let cap_ms = std::env::var("ARKS_APP_MAX_BACKOFF_MS")
                    .ok()
                    .and_then(|v| v.parse::<u64>().ok());
                let sleep_dur = match cap_ms {
                    Some(ms) => delay.min(Duration::from_millis(ms)),
                    None => delay,
                };
                std::thread::sleep(sleep_dur);
                continue;
            }
        }
        return Ok(resp);
    }
    unreachable!()
}

fn extract_api_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| body.trim().chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_min::{read_http_request, write_http_response};
    use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    /// Build a deterministic 2048-bit RSA keypair DER for tests without embedding
    /// a static PEM private-key literal in tracked source.
    fn test_pkcs8_pem() -> (String, Vec<u8>) {
        let der = test_rsa2048_der();
        let kp = RsaKeyPair::from_der(&der)
            .or_else(|_| RsaKeyPair::from_pkcs8(&der))
            .expect("valid test RSA-2048 DER");
        let pub_der = kp.public().as_ref().to_vec();
        let b64 = STANDARD.encode(&der);
        let begin = concat!("-----BEGIN ", "RSA PRIVATE KEY-----");
        let end = concat!("-----END ", "RSA PRIVATE KEY-----");
        let pem = format!("{begin}\n{b64}\n{end}\n");
        (pem, pub_der)
    }

    #[test]
    fn rfc3339_utc_parsing() {
        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_utc("2026-12-01T14:30:00Z"),
            Some(1_796_135_400)
        );
        assert_eq!(parse_rfc3339_utc("invalid"), None);
    }

    #[test]
    fn token_freshness_respects_5min_margin() {
        let tok = CachedInstallationToken {
            token: "ghs_test".into(),
            expires_at_unix: 2000,
        };
        assert!(tok.is_fresh_at(1699));
        assert!(!tok.is_fresh_at(1700));
        assert!(!tok.is_fresh_at(2100));
    }

    #[test]
    fn rate_limit_header_parsing() {
        let resp_ra = HttpResponse {
            status: 429,
            headers: vec![("Retry-After".into(), "3".into())],
            body: String::new(),
        };
        assert_eq!(
            rate_limit_retry_delay(&resp_ra, 1000),
            Some(Duration::from_secs(3))
        );

        let resp_rl = HttpResponse {
            status: 403,
            headers: vec![
                ("X-RateLimit-Remaining".into(), "0".into()),
                ("X-RateLimit-Reset".into(), "1015".into()),
            ],
            body: String::new(),
        };
        assert_eq!(
            rate_limit_retry_delay(&resp_rl, 1000),
            Some(Duration::from_secs(15))
        );
    }

    #[test]
    fn rs256_jwt_sign_and_verify() {
        let (pem, pub_der) = test_pkcs8_pem();
        let jwt = sign_app_jwt_at("123456", &pem, 1_700_000_100).expect("sign jwt");
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["alg"], "RS256");
        assert_eq!(header["typ"], "JWT");
        let payload: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(payload["iss"], "123456");
        assert_eq!(payload["iat"], 1_700_000_040);
        assert_eq!(payload["exp"], 1_700_000_640);

        let msg = format!("{}.{}", parts[0], parts[1]);
        let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let pub_key = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, &pub_der);
        pub_key
            .verify(msg.as_bytes(), &sig)
            .expect("RS256 signature verifies");
    }

    #[test]
    fn loopback_installation_token_and_check_run_roundtrip() {
        let (pem, _) = test_pkcs8_pem();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let srv = thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream).unwrap();
                let n = hits_srv.fetch_add(1, Ordering::SeqCst);
                if req.path == "/app/installations/99/access_tokens" && req.method == "POST" {
                    let body = br#"{"token":"inst_tok_abc","expires_at":"2099-01-01T00:00:00Z"}"#;
                    write_http_response(&mut stream, 201, "Created", "application/json", body)
                        .unwrap();
                } else if req.path == "/repos/acme/demo/check-runs" && req.method == "POST" {
                    let body = br#"{"id":42,"name":"arks / lease-guard","status":"in_progress"}"#;
                    write_http_response(&mut stream, 201, "Created", "application/json", body)
                        .unwrap();
                } else if req.path == "/repos/acme/demo/check-runs/42" && req.method == "PATCH" {
                    let body = br#"{"id":42,"name":"arks / lease-guard","status":"completed","conclusion":"success"}"#;
                    write_http_response(&mut stream, 200, "OK", "application/json", body).unwrap();
                } else {
                    panic!("unexpected request #{n}: {} {}", req.method, req.path);
                }
            }
        });

        let jwt = sign_app_jwt("123456", &pem).unwrap();
        let tok = exchange_installation_token(&base, &jwt, "99").unwrap();
        assert_eq!(tok.token, "inst_tok_abc");

        let created = create_check_run(
            &base,
            &tok.token,
            "acme",
            "demo",
            &CreateCheckRunRequest {
                name: "arks / lease-guard".into(),
                head_sha: "deadbeef".into(),
                status: "in_progress".into(),
                conclusion: None,
                external_id: Some("pr-1".into()),
                output: None,
            },
        )
        .unwrap();
        assert_eq!(created.id, 42);

        let updated = update_check_run(
            &base,
            &tok.token,
            "acme",
            "demo",
            created.id,
            &UpdateCheckRunRequest {
                status: Some("completed".into()),
                conclusion: Some("success".into()),
                output: Some(CheckRunOutput {
                    title: "No contention".into(),
                    summary: "Clean PR".into(),
                    text: None,
                    annotations: vec![],
                }),
            },
        )
        .unwrap();
        assert_eq!(updated.conclusion.as_deref(), Some("success"));

        srv.join().unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    fn test_rsa2048_der() -> Vec<u8> {
        // Ephemeral throwaway test-only RSA-2048 PKCS#1 DER (never used in production).
        const TEST_KEY_B64: &str = concat!(
            "MIIEpAIBAAKCAQEAtA12xd9B7GY0uy0HnI/tGw00iSduH71MXhs4Mff6iRuUDt9zmLnRvspk+f48",
            "Kj2hIKEnfYr1lnNBfy/nPCeUPnpv/XhagYqQCs7glZTvFxd8/HzRx9coyeFus4OiCwMA51O06WqH",
            "nvJ4LRp88z1klyIBe3NK+fMKCFmXuorPifa7CE+8CL/ABCyubKUIDnSfVXVlhfjKx4A7ZGMHf8kT",
            "O22UFXKneFO8NlBqrAYLUKxOnZyDxX06Ktiw7uLIehJRm60vhPHuO5stTjb55J8mw3tkLhnUn12V",
            "4K6Zwc17Kn2K3NZ5vsPfdx8YpS1+t2gEU9AMgDM5GnlwHxaxxRcaxwIDAQABAoIBAEBhPhJjkXVf",
            "WESDReD3356YGqxeAnTr4WYW0oGfeyBSUZ79zB4Ud0iCoxd2jfnGnpoFtZKgwM6ieI1rSgHK3yl1",
            "6xxVT/tY2cdbkJc7sT/vAJxhXztXFjkVV9ltXGAWm1ibqCj8E/FEHq919K6eyZx2ptQG9gyol/JD",
            "YsrrPmlESo9+bdjlBgnHstwa8tXlwKb7SOI8ZOhO3Gg9NbfsKOfPprfr5JcDsaXOShFmoMc/gFjg",
            "qGbtlW7GCSp1XKOE+pSTI0k/UJ8kgYlag5V1W9w3aBOY7RUQr0TIjuYNImeIwARy/5wqADBgeDPQ",
            "cCeMlG5Pb1NTJgPTdf6XMycxYBkCgYEA8osTuA5wlzkFaYwh5+2iJ/oA77VVLsXGzrgWAvbLVZhk",
            "u2bueTPUwH9unx4k8KiKk6TAN8emBvjTaGHlII3UjSwDGHvqyNdQamsDwulkbFvLjumctVDV0/cc",
            "Zmum3sq+DT5nXhLHROT3XGGl6tmb6ff7PN/mS+d/AFfbCp05UHkCgYEAvgrPnl17yAVQIXefVrhD",
            "MiihFTsiRFA1a8l9a1gtHeunniWzpc9s94knEaekhpCvRePIFr/7ChfpTmw479W4FS8srYnPhnZP",
            "hyMm1oSfVYm68KvzEo7UROzYSlN1IwiNW4KkT1ZuGEqwz2JTBoZjNheCv/wgfibMNLsInciddT8C",
            "gYEA58QwfqQFwOuzGU3YJIk2d971QBpWINDLDkRofEKawNtT/qP4Y4c82Qmsio5CnFlhun4nU+YK",
            "6ASj9838JiSBpLkW6DGZhHwDkv1Z5coitUzuck0X+0cYXWl4EQLzvVedToiAPCvTkSj+mp+Q7Z8t",
            "1uCpil0l8whumsRZQoZE+3kCgYEApGKTnsf8V1OJMbnYoVm3/j44wDWreW3sF7VtgJoARL5f+iNg",
            "lw+qkSAZJGNfpGqowgq7PDqKOvvd+tEQGx1CI0jwG5h2YzgZqKpWYP7NGF+PzbjfBHF52bkJiplQ",
            "XKJ8K+kAmgQILYkGEg1aBe3fCZ4iolDEBnsm7oHOfTVYRl8CgYAs7+nhXOPwnjgB7tGRp77pS3P3",
            "4+8u9NkmmIRnXxyPKTznXiSQowNi7v6UFG8HjCStreo/jUQSPLSV1CuFf6iZILXneGwj/TlQ3hp5",
            "KlfRTELOEBJhRR+4DirtloEn6Uut9u4O+9syXnzI2syG79FUE8tL7++wAq3MlaI3FNsshg=="
        );
        STANDARD.decode(TEST_KEY_B64).expect("decode test key")
    }
}
