//! Pure-Rust AWS SigV4 (`AWS4-HMAC-SHA256`) S3-compatible presigned URL backend
//! for Git LFS Batch transfers (`G68` Wave 7A).
//!
//! Uses `ring::hmac` (`HMAC_SHA256`) and `sha2::Sha256` with zero external SDK crates.

use arks_net::ipv6::{format_http_host_header, is_forbidden_ssrf_ip, parse_authority_host_port};
use ring::hmac;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv6Addr};
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq as _;

pub const DEFAULT_PRESIGN_EXPIRES_SECS: u64 = 900;
pub const MIN_PRESIGN_EXPIRES_SECS: u64 = 1;
pub const MAX_PRESIGN_EXPIRES_SECS: u64 = 604_800;

const SIGV4_ALG: &str = "AWS4-HMAC-SHA256";
const SIGV4_SVC: &str = "s3";
const SIGV4_TERM: &str = "aws4_request";
const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";
const MAX_FUTURE_SKEW_SECS: u64 = 300;

/// S3-compatible object storage configuration for Git LFS presigned URL generation.
#[derive(Clone, PartialEq, Eq)]
pub struct S3PresignConfig {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub key_prefix: String,
    pub expires_secs: u64,
    pub path_style: bool,
}

impl std::fmt::Debug for S3PresignConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3PresignConfig")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .field("key_prefix", &self.key_prefix)
            .field("expires_secs", &self.expires_secs)
            .field("path_style", &self.path_style)
            .finish()
    }
}

/// Presigned S3 transfer action emitted into Git LFS Batch responses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresignedS3Action {
    pub href: String,
    pub expires_in: u64,
    pub headers: Vec<(String, String)>,
}

struct ParsedEndpoint {
    scheme: &'static str,
    host: String,
    port: Option<u16>,
    base_path: String,
}

impl S3PresignConfig {
    /// Load S3 presigned URL settings from `ARKS_LFS_S3_*` environment variables.
    pub fn from_env() -> Option<Self> {
        let env = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let endpoint = env("ARKS_LFS_S3_ENDPOINT")?;
        let path_style = match env("ARKS_LFS_S3_PATH_STYLE") {
            Some(v) => matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
            None => parse_strict_endpoint(&endpoint)
                .map(|ep| ep.host.parse::<IpAddr>().is_ok() || is_loopback(&ep.host))
                .unwrap_or(false),
        };
        Some(Self {
            endpoint,
            bucket: env("ARKS_LFS_S3_BUCKET")?,
            region: env("ARKS_LFS_S3_REGION")?,
            access_key_id: env("ARKS_LFS_S3_ACCESS_KEY_ID")?,
            secret_access_key: env("ARKS_LFS_S3_SECRET_ACCESS_KEY")?,
            session_token: env("ARKS_LFS_S3_SESSION_TOKEN"),
            key_prefix: env("ARKS_LFS_S3_PREFIX").unwrap_or_default(),
            expires_secs: env("ARKS_LFS_S3_EXPIRES")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(DEFAULT_PRESIGN_EXPIRES_SECS)
                .clamp(MIN_PRESIGN_EXPIRES_SECS, MAX_PRESIGN_EXPIRES_SECS),
            path_style,
        })
    }

    /// Validate endpoint scheme, SSRF boundaries, bucket, region, and credentials.
    pub fn validate(&self) -> Result<(), String> {
        validate_config(self, &parse_strict_endpoint(&self.endpoint)?)
    }
}

/// Current UTC Unix timestamp in seconds.
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Canonical relative S3 object key for a 64-hex Git LFS SHA-256 OID.
pub fn lfs_object_key(oid: &str) -> String {
    if oid.len() >= 4 {
        format!("lfs/objects/{}/{}/{oid}", &oid[0..2], &oid[2..4])
    } else {
        format!("lfs/objects/{oid}")
    }
}

/// Generate a pure-Rust `AWS4-HMAC-SHA256` presigned S3 URL with `UNSIGNED-PAYLOAD`
/// and strict `host` canonical header signing.
pub fn presign_s3_url(
    cfg: &S3PresignConfig,
    method: &str,
    object_key: &str,
    unix_secs: u64,
) -> Result<PresignedS3Action, String> {
    let ep = parse_strict_endpoint(&cfg.endpoint)?;
    validate_config(cfg, &ep)?;
    let method_up = check_method(method)?;
    let p = cfg.key_prefix.trim().trim_matches('/');
    let k = object_key.trim().trim_start_matches('/');
    if k.is_empty()
        || [p, k].iter().any(|s| {
            s.chars().any(char::is_control) || s.contains('\\') || s.split('/').any(|c| c == "..")
        })
    {
        return Err("invalid S3 object key or prefix".into());
    }
    let full_key = if p.is_empty() {
        k.into()
    } else {
        format!("{p}/{k}")
    };
    let def_port = if ep.scheme == "https" { 443 } else { 80 };
    let vh = format!("{}.{}", cfg.bucket, ep.host);
    let host_target = if cfg.path_style { &ep.host } else { &vh };
    let host_hdr = format_http_host_header(host_target, ep.port, def_port);
    let raw_path = if cfg.path_style {
        join_segments(&[&ep.base_path, &cfg.bucket, &full_key])
    } else {
        join_segments(&[&ep.base_path, &full_key])
    };
    let uri = uri_encode(&raw_path, false);
    let (date, amz_date) = format_amz_timestamps(unix_secs)?;
    let expires = cfg
        .expires_secs
        .clamp(MIN_PRESIGN_EXPIRES_SECS, MAX_PRESIGN_EXPIRES_SECS);
    let scope = format!("{date}/{}/{SIGV4_SVC}/{SIGV4_TERM}", cfg.region);
    let mut params = vec![
        ("X-Amz-Algorithm".into(), SIGV4_ALG.into()),
        (
            "X-Amz-Credential".into(),
            format!("{}/{scope}", cfg.access_key_id),
        ),
        ("X-Amz-Date".into(), amz_date.clone()),
        ("X-Amz-Expires".into(), expires.to_string()),
        ("X-Amz-SignedHeaders".into(), "host".into()),
    ];
    if let Some(tok) = cfg.session_token.as_deref().filter(|s| !s.is_empty()) {
        params.push(("X-Amz-Security-Token".into(), tok.to_string()));
    }
    let canon_q = build_canonical_query(&params);
    let sig = sign_v4(cfg, &date, &amz_date, &method_up, &uri, &canon_q, &host_hdr);
    let href = format!(
        "{}://{host_hdr}{uri}?{canon_q}&X-Amz-Signature={sig}",
        ep.scheme
    );
    let headers = if method_up == "PUT" {
        vec![("Content-Type".into(), "application/octet-stream".into())]
    } else {
        Vec::new()
    };
    Ok(PresignedS3Action {
        href,
        expires_in: expires,
        headers,
    })
}

/// Verify an incoming `AWS4-HMAC-SHA256` presigned S3 query string against `cfg`.
pub fn verify_presigned_s3_query(
    cfg: &S3PresignConfig,
    method: &str,
    request_path: &str,
    raw_query: &str,
    host_header: &str,
    now_unix: u64,
) -> Result<(), String> {
    cfg.validate()?;
    let method_up = check_method(method)?;
    let host = host_header.trim().to_ascii_lowercase();
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("invalid host header".into());
    }
    if !request_path.starts_with('/') {
        return Err("request path must start with '/'".into());
    }
    let decoded = request_path
        .split('/')
        .map(percent_decode_strict)
        .collect::<Result<Vec<_>, _>>()?
        .join("/");
    let uri = uri_encode(&decoded, false);

    let mut amz: BTreeMap<String, String> = BTreeMap::new();
    let mut unsigned: Vec<(String, String)> = Vec::new();
    for pair in raw_query.split('&').filter(|p| !p.is_empty()) {
        let (rk, rv) = pair
            .split_once('=')
            .ok_or_else(|| format!("malformed query `{pair}`"))?;
        let (k, v) = (percent_decode_strict(rk)?, percent_decode_strict(rv)?);
        if k.starts_with("X-Amz-") && amz.insert(k.clone(), v.clone()).is_some() {
            return Err(format!("duplicate {k}"));
        }
        if k != "X-Amz-Signature" {
            unsigned.push((k, v));
        }
    }
    let req = |k: &str| {
        amz.get(k)
            .map(String::as_str)
            .ok_or_else(|| format!("missing {k}"))
    };
    if req("X-Amz-Algorithm")? != SIGV4_ALG || req("X-Amz-SignedHeaders")? != "host" {
        return Err("invalid SigV4 algorithm or signed headers".into());
    }
    let parts: Vec<&str> = req("X-Amz-Credential")?.split('/').collect();
    let [ak, cred_date, rg, sv, tm] = parts.as_slice() else {
        return Err("X-Amz-Credential mismatch".into());
    };
    if !ct_eq(ak, &cfg.access_key_id) || *rg != cfg.region || *sv != SIGV4_SVC || *tm != SIGV4_TERM
    {
        return Err("X-Amz-Credential mismatch".into());
    }
    let amz_date = req("X-Amz-Date")?;
    let signed_unix = parse_amz_date(amz_date)
        .filter(|_| amz_date.starts_with(cred_date) && cred_date.len() == 8)
        .ok_or("invalid X-Amz-Date")?;
    let expires: u64 = req("X-Amz-Expires")?
        .parse()
        .map_err(|_| "invalid X-Amz-Expires")?;
    if !(MIN_PRESIGN_EXPIRES_SECS..=MAX_PRESIGN_EXPIRES_SECS).contains(&expires)
        || now_unix > signed_unix.saturating_add(expires)
        || signed_unix > now_unix.saturating_add(MAX_FUTURE_SKEW_SECS)
    {
        return Err("presigned S3 URL expired or outside validity window".into());
    }
    let cfg_tok = cfg.session_token.as_deref().filter(|s| !s.is_empty());
    let qry_tok = amz.get("X-Amz-Security-Token").map(String::as_str);
    if !matches!((cfg_tok, qry_tok), (None, None))
        && !matches!((cfg_tok, qry_tok), (Some(a), Some(b)) if ct_eq(a, b))
    {
        return Err("X-Amz-Security-Token mismatch".into());
    }
    let sig = req("X-Amz-Signature")?;
    if sig.len() != 64 || !sig.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err("malformed X-Amz-Signature".into());
    }
    let canon_q = build_canonical_query(&unsigned);
    let expected = sign_v4(cfg, cred_date, amz_date, &method_up, &uri, &canon_q, &host);
    ct_eq(&expected, sig)
        .then_some(())
        .ok_or_else(|| "invalid SigV4 signature".into())
}

fn check_method(method: &str) -> Result<String, String> {
    let up = method.trim().to_ascii_uppercase();
    matches!(up.as_str(), "GET" | "PUT" | "HEAD" | "DELETE")
        .then_some(up)
        .ok_or_else(|| format!("unsupported S3 HTTP method `{method}`"))
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host.parse::<Ipv6Addr>().is_ok_and(|v6| v6.is_loopback())
}

fn parse_strict_endpoint(raw: &str) -> Result<ParsedEndpoint, String> {
    let t = raw.trim();
    let bad_url = t.is_empty()
        || t.chars().any(|c| c.is_whitespace() || c.is_control())
        || t.contains('?')
        || t.contains('#');
    if bad_url {
        return Err("invalid S3 endpoint URL".into());
    }
    let (scheme, rest) = t
        .strip_prefix("https://")
        .map(|r| ("https", r))
        .or_else(|| t.strip_prefix("http://").map(|r| ("http", r)))
        .ok_or("S3 endpoint must use https:// (or http:// on loopback only)")?;
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, ""), |(a, p)| (a, p.trim_end_matches('/')));
    if authority.contains('@') {
        return Err("S3 endpoint must not embed userinfo".into());
    }
    let (raw_host, port) = parse_authority_host_port(authority)?;
    let host = raw_host.to_ascii_lowercase();
    if host.is_empty() || host.contains('%') || host == "metadata" || host.ends_with(".internal") {
        return Err(format!("S3 endpoint host `{host}` is forbidden"));
    }
    if scheme == "http" && !is_loopback(&host) {
        return Err(format!(
            "plaintext http:// forbidden off-loopback (`{host}`)"
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>()
        && is_forbidden_ssrf_ip(ip, false, true)
    {
        return Err(format!("S3 endpoint IP `{host}` is blocked by SSRF policy"));
    }
    if path
        .split('/')
        .any(|s| matches!(s, ".." | ".") || s.contains('\\'))
    {
        return Err("S3 endpoint base path contains traversal segment".into());
    }
    Ok(ParsedEndpoint {
        scheme,
        host,
        port,
        base_path: path.into(),
    })
}

fn validate_config(cfg: &S3PresignConfig, ep: &ParsedEndpoint) -> Result<(), String> {
    let (b, r, ak, sk) = (
        cfg.bucket.as_str(),
        cfg.region.as_str(),
        cfg.access_key_id.as_str(),
        cfg.secret_access_key.as_str(),
    );
    let b_ok = !b.is_empty()
        && b.len() <= 63
        && !b.starts_with('.')
        && !b.ends_with('.')
        && !b.contains("..")
        && b.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'));
    if !b_ok {
        return Err(format!("invalid S3 bucket `{b}`"));
    }
    if !cfg.path_style && ep.host.parse::<IpAddr>().is_ok() {
        return Err("virtual-hosted S3 style cannot use an IP-literal endpoint".into());
    }
    if r.is_empty() || !r.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return Err(format!("invalid S3 region `{r}`"));
    }
    let bad_tok = cfg
        .session_token
        .as_deref()
        .is_some_and(|t| t.chars().any(char::is_control));
    if ak.trim().is_empty()
        || ak.chars().any(|c| c.is_control() || c == '/')
        || sk.is_empty()
        || sk.chars().any(char::is_control)
        || bad_tok
    {
        return Err("invalid S3 credentials".into());
    }
    Ok(())
}

fn join_segments(parts: &[&str]) -> String {
    let joined: Vec<&str> = parts
        .iter()
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty())
        .collect();
    format!("/{}", joined.join("/"))
}

fn uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let ok = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if ok || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn percent_decode_strict(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .and_then(|s| std::str::from_utf8(s).ok())
                .ok_or("invalid percent-encoding")?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| "invalid percent-encoding")?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "non-UTF-8 percent-decoded value".into())
}

fn build_canonical_query(params: &[(String, String)]) -> String {
    let mut enc: Vec<_> = params
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    enc.sort();
    enc.into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
}

fn zeroize_bytes(buf: &mut [u8]) {
    buf.fill(0);
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    let _ = std::hint::black_box(buf);
}

fn derive_signing_key(secret: &str, date: &str, region: &str) -> hmac::Tag {
    let mut root_key = Vec::with_capacity(4 + secret.len());
    root_key.extend_from_slice(b"AWS4");
    root_key.extend_from_slice(secret.as_bytes());
    let k1 = hmac_sha256(&root_key, date.as_bytes());
    zeroize_bytes(&mut root_key);
    let k2 = hmac_sha256(k1.as_ref(), region.as_bytes());
    let k3 = hmac_sha256(k2.as_ref(), SIGV4_SVC.as_bytes());
    hmac_sha256(k3.as_ref(), SIGV4_TERM.as_bytes())
}

fn sign_v4(
    cfg: &S3PresignConfig,
    date: &str,
    amz_date: &str,
    method: &str,
    uri: &str,
    canon_q: &str,
    host: &str,
) -> String {
    let cr = format!("{method}\n{uri}\n{canon_q}\nhost:{host}\n\nhost\n{UNSIGNED_PAYLOAD}");
    let cr_hash = hex_lower(&Sha256::digest(cr.as_bytes()));
    let r = cfg.region.as_str();
    let sts = format!("{SIGV4_ALG}\n{amz_date}\n{date}/{r}/{SIGV4_SVC}/{SIGV4_TERM}\n{cr_hash}");
    let sk = derive_signing_key(&cfg.secret_access_key, date, r);
    hex_lower(hmac_sha256(sk.as_ref(), sts.as_bytes()).as_ref())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn format_amz_timestamps(unix_secs: u64) -> Result<(String, String), String> {
    let (days, rem) = ((unix_secs / 86_400) as i64, unix_secs % 86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let year = (yoe as i64) + era * 400 + i64::from(month <= 2);
    if !(1970..=9999).contains(&year) {
        return Err(format!("timestamp year out of range: {year}"));
    }
    let ds = format!("{year:04}{month:02}{day:02}");
    Ok((ds.clone(), format!("{ds}T{h:02}{m:02}{s:02}Z")))
}

fn parse_amz_date(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' {
        return None;
    }
    let p = |r: std::ops::Range<usize>| s.get(r)?.parse::<u32>().ok();
    let (yr, mo, dy) = (p(0..4)?, p(4..6)?, p(6..8)?);
    let (hr, mn, sc) = (p(9..11)?, p(11..13)?, p(13..15)?);
    let leap = (yr.is_multiple_of(4) && !yr.is_multiple_of(100)) || yr.is_multiple_of(400);
    let max_d = match mo {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    let ok = (1970..=9999).contains(&yr)
        && (1..=12).contains(&mo)
        && dy > 0
        && dy <= max_d
        && hr < 24
        && mn < 60
        && sc < 60;
    if !ok {
        return None;
    }
    let y = i64::from(yr) - i64::from(mo <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let doy = (153 * u64::from(if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + u64::from(dy) - 1;
    let days = era * 146_097 + (yoe * 365 + yoe / 4 - yoe / 100 + doy) as i64 - 719_468;
    (days >= 0)
        .then(|| (days as u64) * 86_400 + u64::from(hr) * 3600 + u64::from(mn) * 60 + u64::from(sc))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(ep: &str, bucket: &str, region: &str, idx: u8, ps: bool) -> S3PresignConfig {
        S3PresignConfig {
            endpoint: ep.into(),
            bucket: bucket.into(),
            region: region.into(),
            access_key_id: format!("TESTACCESSKEY000000{idx}"),
            secret_access_key: format!("test-secret-key-sigv4-vector-000{idx}"),
            session_token: None,
            key_prefix: String::new(),
            expires_secs: 900,
            path_style: ps,
        }
    }

    fn verify_url(cfg: &S3PresignConfig, m: &str, href: &str, now: u64) -> Result<(), String> {
        let rest = href
            .strip_prefix("https://")
            .or_else(|| href.strip_prefix("http://"))
            .unwrap();
        let (host, after) = rest.split_once('/').unwrap();
        let (tail, query) = after.split_once('?').unwrap();
        verify_presigned_s3_query(cfg, m, &format!("/{tail}"), query, host, now)
    }

    #[test]
    fn sigv4_known_answer_virtual_hosted_and_path_style_vectors() {
        let c1 = mk(
            "https://s3.example.invalid",
            "arks-lfs-bucket",
            "us-east-1",
            1,
            false,
        );
        let k1 = derive_signing_key(&c1.secret_access_key, "20231114", "us-east-1");
        assert_eq!(
            hex_lower(k1.as_ref()),
            "3aa02c6aac67330c5b83345e077b4e7c1b66ec0b01b3defdad4626d0dc36674f"
        );
        let a1 = presign_s3_url(&c1, "GET", "lfs/objects/ab/cd/test.bin", 1_700_000_000).unwrap();
        assert_eq!((a1.expires_in, a1.headers.is_empty()), (900, true));
        assert_eq!(
            a1.href,
            "https://arks-lfs-bucket.s3.example.invalid/lfs/objects/ab/cd/test.bin?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=TESTACCESSKEY0000001%2F20231114%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20231114T221320Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=1b7da6f3193d2574fae90bf829b43669de3a913480c56e74886fcb990626798c"
        );
        verify_url(&c1, "GET", &a1.href, 1_700_000_100).unwrap();

        let mut c2 = mk("http://127.0.0.1:9000", "local-lfs", "eu-west-1", 2, true);
        (c2.session_token, c2.key_prefix, c2.expires_secs) =
            (Some("sess/tok+1=".into()), "tenant/a".into(), 86_400);
        let k2 = derive_signing_key(&c2.secret_access_key, "20130524", "eu-west-1");
        assert_eq!(
            hex_lower(k2.as_ref()),
            "97534cd7f91fb3c4f1d9ce7a2d8154adca767d3b4e1eeb02d7ff74602e41f79d"
        );
        let a2 = presign_s3_url(&c2, "PUT", "obj 1+2.bin", 1_369_353_600).unwrap();
        assert_eq!(
            a2.headers,
            vec![("Content-Type".into(), "application/octet-stream".into())]
        );
        assert_eq!(
            a2.href,
            "http://127.0.0.1:9000/local-lfs/tenant/a/obj%201%2B2.bin?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=TESTACCESSKEY0000002%2F20130524%2Feu-west-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-Security-Token=sess%2Ftok%2B1%3D&X-Amz-SignedHeaders=host&X-Amz-Signature=071b230e088752d1cc8e5d3f74ce412a5ad1298d06658d5c068f942dbcdb08ef"
        );
        verify_url(&c2, "PUT", &a2.href, 1_369_353_600).unwrap();

        let mut c3 = mk("http://[::1]:9000", "v6-bucket", "us-west-2", 3, true);
        c3.expires_secs = 300;
        let a3 = presign_s3_url(&c3, "GET", "lfs/objects/aa/bb/obj", 1_700_000_000).unwrap();
        assert!(a3.href.ends_with(
            "X-Amz-Signature=9651648c205e6abc0efbea4bf7999727be7dd7396bb98bc27abb4ae3c8abb838"
        ));
        verify_url(&c3, "GET", &a3.href, 1_700_000_050).unwrap();
    }

    #[test]
    fn sigv4_rejects_tampering_expiry_plaintext_off_loopback_and_ssrf_targets() {
        let mut cfg = mk("http://localhost:9000", "demo-bucket", "us-east-1", 4, true);
        cfg.expires_secs = 60;
        let act = presign_s3_url(&cfg, "GET", "lfs/objects/00/11/obj", 1_700_000_000).unwrap();
        let (host, after) = act
            .href
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        let (tail, q) = after.split_once('?').unwrap();
        let path = format!("/{tail}");
        let mut bad_q = q.to_string();
        let last = bad_q.pop().unwrap();
        bad_q.push(if last == '0' { '1' } else { '0' });
        for (m, p, qq, h, ts) in [
            ("PUT", path.as_str(), q, host, 1_700_000_010),
            ("GET", "/demo-bucket/other", q, host, 1_700_000_010),
            (
                "GET",
                path.as_str(),
                q,
                "evil.example.invalid",
                1_700_000_010,
            ),
            ("GET", path.as_str(), bad_q.as_str(), host, 1_700_000_010),
            ("GET", path.as_str(), q, host, 1_700_000_061),
        ] {
            assert!(verify_presigned_s3_query(&cfg, m, p, qq, h, ts).is_err());
        }
        for ep in [
            "http://s3.example.invalid",
            "ftp://127.0.0.1:9000",
            "file:///etc/passwd",
            "https://169.254.169.254",
            "https://10.0.0.5:9000",
            "https://192.168.1.10:9000",
            "https://[::ffff:169.254.169.254]",
            "https://metadata.cloud.internal",
            "https://user:pass@127.0.0.1:9000",
        ] {
            let mut bad = cfg.clone();
            bad.endpoint = ep.into();
            assert!(presign_s3_url(&bad, "GET", "lfs/objects/00/11/obj", 1_700_000_000).is_err());
        }
    }

    #[test]
    fn s3_presign_config_debug_redacts_secrets() {
        let mut cfg = mk("http://127.0.0.1:9000", "demo-bucket", "us-east-1", 7, true);
        cfg.secret_access_key = "super-secret-signing-value-98765".into();
        cfg.session_token = Some("ephemeral-session-token-54321".into());
        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains("super-secret-signing-value-98765"),
            "secret_access_key leaked in Debug: {rendered}"
        );
        assert!(
            !rendered.contains("ephemeral-session-token-54321"),
            "session_token leaked in Debug: {rendered}"
        );
        assert!(rendered.contains("secret_access_key: \"<redacted>\""));
        assert!(rendered.contains("session_token: Some(\"<redacted>\")"));
        assert!(rendered.contains("demo-bucket"));
        assert!(rendered.contains("TESTACCESSKEY0000007"));

        cfg.session_token = None;
        let rendered_none = format!("{cfg:?}");
        assert!(!rendered_none.contains("super-secret-signing-value-98765"));
        assert!(rendered_none.contains("session_token: None"));
    }
}
