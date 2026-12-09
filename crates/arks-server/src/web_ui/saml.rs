//! SAML 2.0 Service Provider (SP) authentication for `arks serve` (Wave 7B).
//!
//! SQLite WAL config & 600 s single-use challenges in `<active_forge_dir>/enterprise_id.db`,
//! strict XXE/DoS and anti-XSW defenses, XML-DSig SHA-256 + RSA-SHA256 / ECDSA-P256-SHA256
//! verification via `ring`, and hardened `ForgeStore` session cookies with audit logging.

#![forbid(unsafe_code)]

use super::sqlite_compat::{
    self, Connection, ErrorCode, OpenFlags, OptionalExtension as _, Transaction,
    TransactionBehavior, params,
};
use super::{
    admin_2fa::record_audit,
    auth_api::{
        SESSION_ABS_SECS, audit_req_meta, corrupt_store_json_response, csprng_bytes, ct_str_eq,
        enforce_admin_rbac, generate_token, hash_session_token, json_response, resolve_actor,
        session_cookie_header,
    },
    store::{
        ForgeStore, SessionRecord, UserAccount, active_forge_dir, now_unix, parse_form_urlencoded,
    },
};
use crate::http::{HttpRequest, HttpResponse};
use arks_net::ipv6::{is_forbidden_ssrf_ip, parse_authority_host_port};
use arks_repo::Repository;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use flate2::{Compression, write::DeflateEncoder};
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    fmt::Display,
    io::Write as _,
    net::IpAddr,
    ops::Range,
    path::Path,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq as _;

const MAX_XML: usize = 256 * 1024;
const CHALLENGE_TTL: i64 = 600;
const MAX_ACTIVE_CHALLENGES: i64 = 4096;
const SKEW: i64 = 60;
const DIG_SHA256: &str = "http://www.w3.org/2001/04/xmlenc#sha256";
const SIG_RSA256: &str = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256";
const SIG_EC256: &str = "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256";
const INIT_SQL: &str = "PRAGMA busy_timeout=10000;PRAGMA journal_mode=WAL;PRAGMA synchronous=NORMAL;PRAGMA foreign_keys=ON;CREATE TABLE IF NOT EXISTS saml_config(id INTEGER PRIMARY KEY CHECK(id=1),entity_id TEXT NOT NULL,acs_url TEXT NOT NULL,idp_sso_url TEXT NOT NULL,idp_entity_id TEXT NOT NULL,idp_spki_der_b64 TEXT NOT NULL,allow_jit_provisioning INTEGER NOT NULL DEFAULT 0,updated_at INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS saml_challenges(request_id TEXT PRIMARY KEY,created_at INTEGER NOT NULL,expires_at INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS saml_used_assertions(issuer TEXT NOT NULL,assertion_id TEXT NOT NULL,expires_at INTEGER NOT NULL,PRIMARY KEY(issuer,assertion_id));";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamlSpConfig {
    pub entity_id: String,
    pub acs_url: String,
    pub idp_sso_url: String,
    pub idp_entity_id: String,
    pub idp_spki_der_b64: String,
    pub allow_jit_provisioning: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamlVerifiedAssertion {
    pub assertion_id: String,
    pub issuer: String,
    pub name_id: String,
    pub in_response_to: Option<String>,
    pub groups: Vec<String>,
    pub not_on_or_after: i64,
}

type ApiRes = Result<HttpResponse, HttpResponse>;
type OptRes = Result<Option<HttpResponse>, HttpResponse>;
type XmlSpan<'a> = (Range<usize>, Range<usize>, &'a str);

fn er<T>(m: impl Display) -> Result<T, String> {
    Err(m.to_string())
}
fn ej(st: u16, m: impl Display) -> HttpResponse {
    json_response(st, &json!({"ok": false, "error": m.to_string()}))
}
fn resp(status: u16, ct: &str, body: Vec<u8>, hdrs: Vec<(String, String)>) -> HttpResponse {
    let (content_type, extra_headers) = (ct.into(), hdrs);
    HttpResponse {
        status,
        content_type,
        body,
        www_authenticate: None,
        extra_headers,
    }
}
macro_rules! bail {
    ($c:expr, $m:expr) => {
        if $c {
            return er($m);
        }
    };
    ($c:expr, $s:expr, $m:expr) => {
        if $c {
            return Err(ej($s, $m));
        }
    };
}

fn with_busy_retry<T>(
    d: &Path,
    mut f: impl FnMut(&mut Connection) -> sqlite_compat::Result<T>,
) -> Result<T, String> {
    let p = active_forge_dir(d).join("enterprise_id.db");
    if let Some(par) = p.parent() {
        std::fs::create_dir_all(par).map_err(|e| format!("dir: {e}"))?;
    }
    let (dl, mut n) = (Instant::now() + Duration::from_secs(15), 0u32);
    loop {
        let r = Connection::open(&p).and_then(|mut c| {
            c.busy_timeout(Duration::from_millis(10_000))?;
            c.execute_batch(INIT_SQL)?;
            f(&mut c)
        });
        match r {
            Ok(v) => return Ok(v),
            Err(e) if n < 128 && Instant::now() < dl => {
                let c = e.sqlite_error_code();
                let b = matches!(c, Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
                    || matches!(e, sqlite_compat::Error::SqliteFailure(x, _) if matches!(x.extended_code & 0xff, 5 | 6));
                bail!(!b, format!("saml db: {e}"));
                std::thread::sleep(Duration::from_millis(2u64 << n.min(5)));
                n += 1;
            }
            Err(e) => return er(format!("saml db: {e}")),
        }
    }
}

fn with_readonly_conn<T>(
    d: &Path,
    mut f: impl FnMut(&Connection) -> sqlite_compat::Result<Option<T>>,
) -> Result<Option<T>, String> {
    let p = active_forge_dir(d).join("enterprise_id.db");
    if !p.is_file() {
        return Ok(None);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let (dl, mut n) = (Instant::now() + Duration::from_secs(15), 0u32);
    loop {
        let r = Connection::open_with_flags(&p, flags).and_then(|mut c| {
            c.busy_timeout(Duration::from_millis(10_000))?;
            f(&c)
        });
        match r {
            Ok(v) => return Ok(v),
            Err(e) if e.to_string().contains("no such table") => return Ok(None),
            Err(e) if n < 128 && Instant::now() < dl => {
                let c = e.sqlite_error_code();
                let b = matches!(c, Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
                    || matches!(e, sqlite_compat::Error::SqliteFailure(x, _) if matches!(x.extended_code & 0xff, 5 | 6));
                bail!(!b, format!("saml db: {e}"));
                std::thread::sleep(Duration::from_millis(2u64 << n.min(5)));
                n += 1;
            }
            Err(e) => return er(format!("saml db: {e}")),
        }
    }
}

fn tx<T>(
    d: &Path,
    mut f: impl FnMut(&Transaction<'_>) -> sqlite_compat::Result<T>,
) -> Result<T, String> {
    with_busy_retry(d, |c| {
        let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&t)?;
        t.commit()?;
        Ok(out)
    })
}

fn hex_enc(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
fn dec_b64(raw: &str) -> Result<Vec<u8>, String> {
    let s: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    bail!(s.is_empty(), "empty base64");
    B64.decode(s.as_bytes())
        .map_err(|_| "invalid base64".into())
}
fn xesc(s: &str) -> String {
    let a = s
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    a.replace('"', "&quot;").replace('\'', "&apos;")
}
fn xun(s: &str) -> String {
    let a = s
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"");
    a.replace("&apos;", "'").replace("&amp;", "&")
}
fn pct_enc(s: &str) -> String {
    let (h, mut o) = (b"0123456789ABCDEF", String::with_capacity(s.len()));
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(char::from(b));
        } else {
            let (hi, lo) = (h[(b >> 4) as usize] as char, h[(b & 15) as usize] as char);
            o.extend(['%', hi, lo]);
        }
    }
    o
}

fn is_numeric_ipv4_seg(s: &str) -> bool {
    !s.is_empty()
        && (s.bytes().all(|b| b.is_ascii_digit())
            || s.strip_prefix("0x")
                .is_some_and(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_hexdigit())))
}

fn is_obfuscated_ip_host(lo: &str) -> bool {
    let h = lo.trim_end_matches('.');
    if h.is_empty() || h.starts_with("0x") || h.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    let segs: Vec<&str> = h.split('.').collect();
    if segs.iter().any(|s| s.is_empty()) {
        return true;
    }
    if segs.iter().all(|s| is_numeric_ipv4_seg(s))
        || segs.last().is_some_and(|last| is_numeric_ipv4_seg(last))
    {
        return true;
    }
    segs.iter().any(|s| {
        s.strip_prefix("0x")
            .is_some_and(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_hexdigit()))
            || (s.len() > 1 && s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn check_url(url: &str, f: &str) -> Result<(), String> {
    bail!(url.chars().any(char::is_control), format!("{f}: bad URL"));
    let t = url.trim();
    let bad_c = |c: char| c.is_whitespace() || c.is_control() || "<>\"'\\".contains(c);
    let bad_u = t.is_empty() || t.len() > 2048 || t.chars().any(bad_c);
    bail!(bad_u, format!("{f}: bad URL"));
    let (https, rest) = match t.split_once("://") {
        Some(("https", r)) => (true, r),
        Some(("http", r)) => (false, r),
        _ => return er(format!("{f}: requires https:// or loopback http://")),
    };
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    bail!(auth.contains('@'), format!("{f}: userinfo rejected"));
    let (host, _) = parse_authority_host_port(auth).map_err(|e| format!("{f}: {e}"))?;
    let lo = host.to_ascii_lowercase();
    let ssrf = lo.is_empty() || lo == "metadata" || lo.ends_with(".internal") || lo.contains('%');
    bail!(ssrf, format!("{f}: SSRF host blocked"));
    if let Ok(ip) = lo.parse::<IpAddr>() {
        let blk = is_forbidden_ssrf_ip(ip, false, true) || (!https && !ip.is_loopback());
        bail!(blk, format!("{f}: IP blocked"));
        return Ok(());
    }
    bail!(
        is_obfuscated_ip_host(&lo),
        format!("{f}: obfuscated IP host blocked")
    );
    let non_lo = !https && lo != "localhost" && !lo.ends_with(".localhost");
    bail!(non_lo, format!("{f}: http:// loopback only"));
    Ok(())
}

fn validate_cfg(c: &SamlSpConfig) -> Result<(), String> {
    let empty = c.entity_id.trim().is_empty() || c.idp_entity_id.trim().is_empty();
    bail!(empty, "entity_id required");
    check_url(&c.acs_url, "acs_url")?;
    check_url(&c.idp_sso_url, "idp_sso_url")?;
    let der = dec_b64(&c.idp_spki_der_b64)?;
    let ok = extract_spki_key(&der, true).is_ok() || extract_spki_key(&der, false).is_ok();
    bail!(!ok, "idp_spki_der_b64 must be RSA or P-256 DER");
    Ok(())
}

/// Persist the SAML 2.0 SP configuration in `<active_forge_dir>/enterprise_id.db`.
pub fn save_saml_config(common_dir: &Path, cfg: &SamlSpConfig) -> Result<(), String> {
    validate_cfg(cfg)?;
    let (now, jit) = (now_unix(), i64::from(cfg.allow_jit_provisioning));
    let q = "INSERT INTO saml_config(id,entity_id,acs_url,idp_sso_url,idp_entity_id,idp_spki_der_b64,allow_jit_provisioning,updated_at) VALUES(1,?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(id) DO UPDATE SET entity_id=excluded.entity_id,acs_url=excluded.acs_url,idp_sso_url=excluded.idp_sso_url,idp_entity_id=excluded.idp_entity_id,idp_spki_der_b64=excluded.idp_spki_der_b64,allow_jit_provisioning=excluded.allow_jit_provisioning,updated_at=excluded.updated_at";
    let (e, a) = (cfg.entity_id.trim(), cfg.acs_url.trim());
    let (s, ie) = (cfg.idp_sso_url.trim(), cfg.idp_entity_id.trim());
    let k = cfg.idp_spki_der_b64.trim();
    tx(common_dir, |t| {
        t.execute(q, params![e, a, s, ie, k, jit, now])?;
        Ok(())
    })
}

/// Load the SAML 2.0 SP configuration from `<active_forge_dir>/enterprise_id.db`.
pub fn load_saml_config(common_dir: &Path) -> Result<Option<SamlSpConfig>, String> {
    let q = "SELECT entity_id,acs_url,idp_sso_url,idp_entity_id,idp_spki_der_b64,allow_jit_provisioning FROM saml_config WHERE id=1";
    with_readonly_conn(common_dir, |c| {
        let r = c.query_row(q, [], |r| {
            Ok(SamlSpConfig {
                entity_id: r.get(0)?,
                acs_url: r.get(1)?,
                idp_sso_url: r.get(2)?,
                idp_entity_id: r.get(3)?,
                idp_spki_der_b64: r.get(4)?,
                allow_jit_provisioning: r.get::<_, i64>(5)? != 0,
            })
        });
        r.optional()
    })
}

fn fmt_iso(ts: i64) -> String {
    let z = ts.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = (yoe as i64) + era * 400 + i64::from(m <= 2);
    let s = ts.rem_euclid(86_400);
    let (h, mi, sc) = (s / 3600, (s % 3600) / 60, s % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{sc:02}Z")
}

fn parse_iso(raw: &str) -> Result<i64, String> {
    let (s, b) = (raw.trim(), raw.trim().as_bytes());
    let sep = s.len() >= 20 && s.is_ascii() && [b[4], b[7], b[13], b[16]] == *b"--::";
    bail!(!sep || !matches!(b[10], b'T' | b't'), "invalid ISO-8601");
    let du = |sl: &str| -> Result<u32, String> {
        bail!(!sl.bytes().all(|c| c.is_ascii_digit()), "bad digit");
        sl.parse().map_err(|_| "bad int".into())
    };
    let (yr, mo, dy) = (du(&s[0..4])?, du(&s[5..7])?, du(&s[8..10])?);
    let (hh, mm, ss) = (du(&s[11..13])?, du(&s[14..16])?, du(&s[17..19])?);
    let lp = (yr.is_multiple_of(4) && !yr.is_multiple_of(100)) || yr.is_multiple_of(400);
    bail!(!(1..=12).contains(&mo), "month range");
    let dm = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][(mo - 1) as usize];
    let oob = dy == 0 || dy > dm + u32::from(mo == 2 && lp) || hh > 23 || mm > 59 || ss > 59;
    bail!(oob, "timestamp out of range");
    let mut tz = &s[19..];
    if let Some(f) = tz.strip_prefix('.') {
        let n = f.bytes().take_while(u8::is_ascii_digit).count();
        bail!(n == 0, "empty fraction");
        tz = &f[n..];
    }
    let mut off = 0i64;
    if !tz.eq_ignore_ascii_case("z") {
        let tb = tz.as_bytes();
        let ok_t = tz.len() == 6 && matches!(tb[0], b'+' | b'-') && tb[3] == b':';
        bail!(!ok_t, "unsupported timezone");
        let (th, tm) = (du(&tz[1..3])?, du(&tz[4..6])?);
        bail!(th > 23 || tm > 59, "tz range");
        off = [1, -1][usize::from(tb[0] == b'-')] * (i64::from(th) * 3600 + i64::from(tm) * 60);
    }
    let y = i64::from(yr) - i64::from(mo <= 2);
    let (era, m) = (y.div_euclid(400), u64::from(mo));
    let yoe = (y - era * 400) as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(dy) - 1;
    let days = era * 146_097 + (yoe * 365 + yoe / 4 - yoe / 100 + doy) as i64 - 719_468;
    Ok(days * 86_400 + i64::from(hh) * 3600 + i64::from(mm) * 60 + i64::from(ss) - off)
}

/// Build SAML 2.0 Service Provider metadata XML (`<md:EntityDescriptor>`).
pub fn build_sp_metadata_xml(cfg: &SamlSpConfig) -> String {
    let (eid, acs) = (xesc(cfg.entity_id.trim()), xesc(cfg.acs_url.trim()));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" entityID=\"{eid}\"><md:SPSSODescriptor AuthnRequestsSigned=\"false\" WantAssertionsSigned=\"true\" protocolSupportEnumeration=\"urn:oasis:names:tc:SAML:2.0:protocol\"><md:NameIDFormat>urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified</md:NameIDFormat><md:AssertionConsumerService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" Location=\"{acs}\" index=\"0\" isDefault=\"true\"/></md:SPSSODescriptor></md:EntityDescriptor>\n"
    )
}

/// Create a single-use SAML 2.0 `AuthnRequest`, persist `request_id` (600 s TTL),
/// and return `(request_id, redirect_url)`.
pub fn begin_saml_authn_request(d: &Path, cfg: &SamlSpConfig) -> Result<(String, String), String> {
    validate_cfg(cfg)?;
    let (req_id, now) = (format!("_arks_{}", hex_enc(&csprng_bytes(16))), now_unix());
    tx(d, |t| {
        let qd = "DELETE FROM saml_challenges WHERE expires_at<=?1";
        let qc = "SELECT COUNT(*) FROM saml_challenges";
        let qe = "DELETE FROM saml_challenges WHERE request_id IN (SELECT request_id FROM saml_challenges ORDER BY created_at ASC LIMIT ?1)";
        let qi = "INSERT INTO saml_challenges(request_id,created_at,expires_at) VALUES(?1,?2,?3)";
        t.execute(qd, params![now])?;
        let cnt: i64 = t.query_row(qc, [], |r| r.get(0))?;
        if cnt >= MAX_ACTIVE_CHALLENGES {
            t.execute(qe, params![cnt - MAX_ACTIVE_CHALLENGES + 1])?;
        }
        t.execute(qi, params![req_id, now, now + CHALLENGE_TTL])?;
        Ok(())
    })?;
    let (rid, iso) = (xesc(&req_id), fmt_iso(now));
    let (sso, acs) = (xesc(cfg.idp_sso_url.trim()), xesc(cfg.acs_url.trim()));
    let eid = xesc(cfg.entity_id.trim());
    let xml = format!(
        "<samlp:AuthnRequest xmlns:samlp=\"urn:oasis:names:tc:SAML:2.0:protocol\" xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\" ID=\"{rid}\" Version=\"2.0\" IssueInstant=\"{iso}\" Destination=\"{sso}\" AssertionConsumerServiceURL=\"{acs}\" ProtocolBinding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\"><saml:Issuer>{eid}</saml:Issuer></samlp:AuthnRequest>"
    );
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
    let w = enc.write_all(xml.as_bytes());
    w.and_then(|()| enc.finish())
        .map_err(|e| format!("deflate: {e}"))
        .map(|def| {
            let sep = ['?', '&'][usize::from(cfg.idp_sso_url.contains('?'))];
            let (base, qv) = (cfg.idp_sso_url.trim(), pct_enc(&B64.encode(&def)));
            (req_id, format!("{base}{sep}SAMLRequest={qv}"))
        })
}

fn read_tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8]), String> {
    let (&tag, r) = input.split_first().ok_or("truncated DER")?;
    let (&l0, r) = r.split_first().ok_or("truncated DER len")?;
    let (len, r) = if l0 < 0x80 {
        (usize::from(l0), r)
    } else {
        let n = usize::from(l0 & 0x7f);
        bail!(n == 0 || n > 3 || r.len() < n, "invalid DER length");
        let len = r[..n]
            .iter()
            .fold(0usize, |a, &b| (a << 8) | usize::from(b));
        bail!(len < 0x80, "non-minimal DER length");
        (len, &r[n..])
    };
    bail!(r.len() < len, "truncated DER value");
    Ok((tag, &r[..len], &r[len..]))
}

fn extract_spki_key(der: &[u8], want_rsa: bool) -> Result<&[u8], String> {
    if !want_rsa && der.len() == 65 && der[0] == 0x04 {
        return Ok(der);
    }
    let (tag, body, trail) = read_tlv(der)?;
    bail!(tag != 0x30 || !trail.is_empty(), "DER must be SEQUENCE");
    let (t1, _, r1) = read_tlv(body)?;
    if t1 == 0x30 {
        let (t2, v2, r2) = read_tlv(r1)?;
        let bad_bs = t2 != 0x03 || !r2.is_empty() || v2.first() != Some(&0);
        bail!(bad_bs, "invalid SPKI BIT STRING");
        let k = &v2[1..];
        let ok =
            (want_rsa && k.first() == Some(&0x30)) || (!want_rsa && k.len() == 65 && k[0] == 4);
        bail!(!ok, "SPKI key mismatch");
        return Ok(k);
    }
    bail!(!want_rsa || t1 != 0x02, "unsupported public key DER");
    Ok(der)
}

fn find_els<'a>(xml: &'a str, target: &str) -> Result<Vec<XmlSpan<'a>>, String> {
    let b = xml.as_bytes();
    let (mut out, mut stk, mut i) = (Vec::new(), Vec::new(), 0usize);
    fn loc(t: &str) -> &str {
        t.rsplit_once(':').map_or(t, |(_, l)| l)
    }
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(r) = xml[i..].strip_prefix("<!--") {
            i += 7 + r.find("-->").ok_or("unterminated comment")?;
            continue;
        }
        if let Some(r) = xml[i..].strip_prefix("<?") {
            i += 4 + r.find("?>").ok_or("unterminated PI")?;
            continue;
        }
        let (mut j, mut q) = (i + 1, None);
        while j < b.len() && !(q.is_none() && b[j] == b'>') {
            if q == Some(b[j]) {
                q = None;
            } else if q.is_none() && matches!(b[j], b'"' | b'\'') {
                q = Some(b[j]);
            }
            j += 1;
        }
        bail!(j >= b.len(), "unterminated XML tag");
        let raw = &xml[i + 1..j];
        if let Some(cl) = raw.strip_prefix('/') {
            if loc(cl.trim()) == target {
                let (os, is, open) = stk.pop().ok_or("stray close")?;
                out.push((os..j + 1, is..i, open));
            }
        } else {
            let e = raw.find([' ', '\t', '\n', '\r', '/']).unwrap_or(raw.len());
            if loc(&raw[..e]) == target {
                if raw.trim_end().ends_with('/') {
                    out.push((i..j + 1, j + 1..j + 1, &xml[i..=j]));
                } else {
                    stk.push((i, j + 1, &xml[i..=j]));
                }
            }
        }
        i = j + 1;
    }
    bail!(!stk.is_empty(), format!("unclosed <{target}>"));
    Ok(out)
}

fn one_el<'a>(xml: &'a str, tag: &str) -> Result<XmlSpan<'a>, String> {
    let mut v = find_els(xml, tag)?;
    bail!(v.len() != 1, format!("expected 1 <{tag}>, got {}", v.len()));
    Ok(v.remove(0))
}

fn attr(open: &str, wanted: &str) -> Option<String> {
    let s = open
        .strip_prefix('<')?
        .strip_suffix('>')?
        .trim_end_matches('/');
    let ws = s.find([' ', '\t', '\n', '\r']).unwrap_or(s.len());
    let mut rest = s[ws..].trim_start();
    while !rest.is_empty() {
        let (k, after_eq) = rest.split_once('=')?;
        let vp = after_eq.trim_start();
        let q = vp.chars().next().filter(|&c| c == '"' || c == '\'')?;
        let (val, tail) = vp[1..].split_once(q)?;
        if k.trim() == wanted {
            return Some(xun(val));
        }
        rest = tail.trim_start();
    }
    None
}

/// Verify a SAML 2.0 Response XML (XXE/DoS, anti-XSW, XML-DSig SHA-256 + RSA/ECDSA, claims).
pub fn verify_saml_response_xml(
    xml: &str,
    cfg: &SamlSpConfig,
    expected_request_id: Option<&str>,
    now_ts: i64,
) -> Result<SamlVerifiedAssertion, String> {
    bail!(xml.len() > MAX_XML || xml.contains('\0'), "XML size/NUL");
    let low = xml.to_ascii_lowercase();
    let dtd = ["<!doctype", "<!entity", "<!element", "<!attlist"];
    let has_dtd = dtd.iter().any(|k| low.contains(k));
    bail!(has_dtd, "DTD/ENTITY rejected (XXE)");
    let (ao, ai, a_open) = one_el(xml, "Assertion")?;
    let aid = attr(a_open, "ID").ok_or("no Assertion ID")?;
    bail!(aid.trim().is_empty(), "empty Assertion ID");
    let (so, _, _) = one_el(xml, "Signature")?;
    bail!(so.start < ai.start || so.end > ai.end, "Signature XSW");
    let sx = &xml[so.clone()];
    let si = &sx[one_el(sx, "SignedInfo")?.0];
    let (ro, _, r_open) = one_el(si, "Reference")?;
    let uri = attr(r_open, "URI").ok_or("no Reference URI")?;
    let bad_u = !ct_str_eq(&uri, &format!("#{aid}"));
    bail!(bad_u, "Reference URI mismatch (XSW)");
    let rx = &si[ro];
    let dm = attr(one_el(rx, "DigestMethod")?.2, "Algorithm");
    bail!(dm.as_deref() != Some(DIG_SHA256), "bad DigestMethod");
    let dv = dec_b64(&rx[one_el(rx, "DigestValue")?.1])?;
    let raw_a = format!("{}{}", &xml[ao.start..so.start], &xml[so.end..ao.end]);
    let ax = raw_a.replace("\r\n", "\n").replace('\r', "\n");
    let d_ok = dv.len() == 32 && bool::from(Sha256::digest(ax.as_bytes()).as_slice().ct_eq(&dv));
    bail!(!d_ok, "SAML DigestValue mismatch");
    let sm = attr(one_el(si, "SignatureMethod")?.2, "Algorithm").ok_or("no SigMethod")?;
    let sb = dec_b64(&sx[one_el(sx, "SignatureValue")?.1])?;
    let der = dec_b64(&cfg.idp_spki_der_b64)?;
    let csi = si.replace("\r\n", "\n").replace('\r', "\n");
    match sm.as_str() {
        SIG_RSA256 => {
            let pk =
                UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, extract_spki_key(&der, true)?);
            bail!(pk.verify(csi.as_bytes(), &sb).is_err(), "RSA sig failed");
        }
        SIG_EC256 => {
            let a =
                [&ECDSA_P256_SHA256_ASN1, &ECDSA_P256_SHA256_FIXED][usize::from(sb.len() == 64)];
            let pk = UnparsedPublicKey::new(a, extract_spki_key(&der, false)?);
            bail!(pk.verify(csi.as_bytes(), &sb).is_err(), "ECDSA sig failed");
        }
        other => return er(format!("unsupported SignatureMethod: {other}")),
    }
    bail!(ax.contains("<!--"), "XML comments forbidden");
    let issuer = xun(ax[one_el(&ax, "Issuer")?.1].trim());
    bail!(issuer != cfg.idp_entity_id.trim(), "SAML Issuer mismatch");
    let (auds, eid) = (find_els(&ax, "Audience")?, cfg.entity_id.trim());
    let aud_ok = auds.iter().any(|x| xun(ax[x.1.clone()].trim()) == eid);
    bail!(!aud_ok, "SAML Audience mismatch");
    let c_open = one_el(&ax, "Conditions")?.2;
    let noa_s = attr(c_open, "NotOnOrAfter").ok_or("no NotOnOrAfter")?;
    let not_on_or_after = parse_iso(&noa_s)?;
    bail!(now_ts - SKEW >= not_on_or_after, "SAML Assertion expired");
    if let Some(nb) = attr(c_open, "NotBefore") {
        bail!(parse_iso(&nb)? > now_ts + SKEW, "Assertion not yet valid");
    }
    let name_id = xun(ax[one_el(&ax, "NameID")?.1].trim());
    bail!(name_id.is_empty(), "SAML NameID is empty");
    let scds = find_els(&ax, "SubjectConfirmationData")?;
    let mut scd: Option<String> = None;
    for s in &scds {
        if let Some(rec) = attr(s.2, "Recipient") {
            bail!(rec.trim() != cfg.acs_url.trim(), "SAML Recipient mismatch");
        }
        if let Some(noa) = attr(s.2, "NotOnOrAfter") {
            bail!(
                now_ts - SKEW >= parse_iso(&noa)?,
                "SAML SubjectConfirmationData expired"
            );
        }
        if let Some(irt) = attr(s.2, "InResponseTo") {
            bail!(irt.trim().is_empty(), "empty SAML InResponseTo");
            if let Some(prev) = scd.as_deref() {
                bail!(!ct_str_eq(prev, &irt), "InResponseTo mismatch");
            }
            scd = Some(irt);
        }
    }
    let rsps = find_els(xml, "Response")?;
    let rsp = rsps.into_iter().find_map(|r| attr(r.2, "InResponseTo"));
    if let Some(b) = rsp.as_deref() {
        let ok = scd.as_deref().is_some_and(|a| ct_str_eq(a, b));
        bail!(!ok, "InResponseTo mismatch");
    }
    let in_response_to = scd;
    if let Some(exp) = expected_request_id {
        let ok = in_response_to.as_deref().is_some_and(|g| ct_str_eq(g, exp));
        bail!(!ok, "InResponseTo mismatch");
    }
    let mut groups = Vec::new();
    for (_, inner, open) in find_els(&ax, "Attribute")? {
        let nm = attr(open, "Name").unwrap_or_default().to_ascii_lowercase();
        if ["groups", "group", "memberof", "role", "roles"].contains(&nm.as_str()) {
            let sub = &ax[inner];
            for (_, vi, _) in find_els(sub, "AttributeValue")? {
                let g = xun(sub[vi].trim());
                if !g.is_empty() && !groups.contains(&g) {
                    groups.push(g);
                }
            }
        }
    }
    Ok(SamlVerifiedAssertion {
        assertion_id: aid,
        issuer,
        name_id,
        in_response_to,
        groups,
        not_on_or_after,
    })
}

fn load_cfg_or(d: &Path) -> Result<SamlSpConfig, HttpResponse> {
    let opt = load_saml_config(d).map_err(|e| ej(500, e))?;
    opt.ok_or_else(|| ej(404, "SAML is not configured"))
}

fn saml_req_cookie_header(val: &str, req: &HttpRequest, clear: bool) -> String {
    let secure = if req.is_https() { "; Secure" } else { "" };
    if clear {
        format!("arks_saml_req=; Path=/auth/saml/acs; HttpOnly; SameSite=Lax; Max-Age=0{secure}")
    } else {
        format!(
            "arks_saml_req={val}; Path=/auth/saml/acs; HttpOnly; SameSite=Lax; Max-Age={CHALLENGE_TTL}{secure}"
        )
    }
}

fn extract_saml_req_cookie(req: &HttpRequest) -> Option<&str> {
    let hdr = req.header("cookie")?;
    for part in hdr.split(';') {
        let t = part.trim();
        if let Some(v) = t.strip_prefix("arks_saml_req=")
            && !v.is_empty()
        {
            return Some(v);
        }
    }
    None
}

fn handle_acs(dir: &Path, req: &HttpRequest) -> ApiRes {
    let cfg = load_cfg_or(dir)?;
    let form = parse_form_urlencoded(&req.body).remove("SAMLResponse");
    let json_r = || -> Option<String> {
        let v: Value = serde_json::from_slice(&req.body).ok()?;
        v.get("SAMLResponse")?.as_str().map(String::from)
    };
    let b64 = form
        .or_else(json_r)
        .ok_or_else(|| ej(400, "missing SAMLResponse"))?;
    let raw = dec_b64(&b64).map_err(|e| ej(400, e))?;
    bail!(raw.len() > MAX_XML, 413, "SAMLResponse too large");
    let xml = String::from_utf8(raw).map_err(|_| ej(400, "not UTF-8"))?;
    let now = now_unix();
    let a = verify_saml_response_xml(&xml, &cfg, None, now).map_err(|e| ej(401, e))?;
    let Some(rid) = a.in_response_to.as_deref() else {
        return Err(ej(401, "missing InResponseTo"));
    };
    let expected_hash = hex_enc(&Sha256::digest(rid.as_bytes()));
    let ck_ok = extract_saml_req_cookie(req).is_some_and(|v| ct_str_eq(v, &expected_hash));
    bail!(!ck_ok, 401, "SAML login CSRF cookie missing or mismatched");
    let tx_status = tx(dir, |t| {
        let q1 = "DELETE FROM saml_challenges WHERE expires_at<=?1";
        let q1u = "DELETE FROM saml_used_assertions WHERE expires_at<=?1";
        let q2 = "DELETE FROM saml_challenges WHERE request_id=?1 AND expires_at>?2";
        let q3 = "INSERT OR IGNORE INTO saml_used_assertions(issuer,assertion_id,expires_at) VALUES(?1,?2,?3)";
        t.execute(q1, params![now])?;
        t.execute(q1u, params![now])?;
        if t.execute(q2, params![rid, now])? != 1 {
            return Ok(1u8);
        }
        let used_exp = a.not_on_or_after.saturating_add(SKEW).max(now + CHALLENGE_TTL);
        if t.execute(q3, params![a.issuer, a.assertion_id, used_exp])? != 1 {
            return Ok(2u8);
        }
        Ok(0u8)
    })
    .map_err(|e| ej(500, e))?;
    bail!(tx_status == 1, 401, "SAML challenge invalid or replayed");
    bail!(tx_status == 2, 401, "SAML assertion already used");

    let mut store = ForgeStore::lock_mut(dir);
    if store.corrupt {
        return Err(corrupt_store_json_response());
    }
    let ext = format!("saml:{}|{}", a.issuer, a.name_id);
    let hit = store.users.iter().find(|u| u.external_ids.contains(&ext));
    let user = if let Some(u) = hit {
        u.username.clone()
    } else {
        bail!(!cfg.allow_jit_provisioning, 403, "JIT disabled");
        let base = a.name_id.rsplit(':').next().unwrap_or(&a.name_id);
        let ok_c = |c: &char| c.is_ascii_alphanumeric() || "_-.".contains(*c);
        let mut u: String = base.chars().filter(ok_c).take(40).collect();
        let h = hex_enc(&Sha256::digest(ext.as_bytes()));
        if u.is_empty() {
            u = format!("saml_{}", &h[..8]);
        }
        let mut cand = u.clone();
        let mut suffix = 1u32;
        while store
            .users
            .iter()
            .any(|x| x.username.eq_ignore_ascii_case(&cand))
        {
            bail!(suffix > 1000, 409, "unable to allocate unique username");
            cand = if suffix == 1 {
                format!("{u}_{}", &h[..6])
            } else {
                format!("{u}_{}_{suffix}", &h[..6])
            };
            suffix += 1;
        }
        let role = "reader".to_string();
        store.users.push(UserAccount {
            username: cand.clone(),
            password_hash: String::new(),
            role,
            ssh_keys: vec![],
            created_at: now,
            totp_secret_b32: None,
            recovery_codes: vec![],
            external_ids: vec![ext],
        });
        cand
    };
    let (tok, csrf) = (generate_token("arks_sess_"), generate_token("csrf_"));
    store.sessions.push(SessionRecord {
        token: hash_session_token(&tok),
        username: user.clone(),
        csrf_token: csrf,
        expires_at: now + SESSION_ABS_SECS,
        last_seen_at: now,
    });
    store.commit().map_err(|e| ej(500, e))?;
    let meta = audit_req_meta(req);
    let msg = format!("iss={} id={} {meta}", a.issuer, a.assertion_id);
    record_audit(dir, &user, "auth.saml.login", &msg);
    let acc = req.header("accept").unwrap_or("");
    let mut r = if acc.contains("application/json") {
        let j = json!({"ok": true, "username": user, "issuer": a.issuer, "groups": a.groups});
        json_response(200, &j)
    } else {
        let loc = vec![("Location".into(), "/".into())];
        resp(303, "text/plain; charset=utf-8", vec![], loc)
    };
    let ck = session_cookie_header(&tok, req, false);
    let clear_saml = saml_req_cookie_header("", req, true);
    r.extra_headers.push(("Set-Cookie".into(), ck));
    r.extra_headers.push(("Set-Cookie".into(), clear_saml));
    r.extra_headers
        .push(("Cache-Control".into(), "no-store".into()));
    Ok(r)
}

fn dispatch(d: &Path, st: &ForgeStore, r: &HttpRequest) -> OptRes {
    Ok(Some(match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/auth/saml/metadata") => {
            let h = vec![("X-Content-Type-Options".into(), "nosniff".into())];
            let ct = "application/samlmetadata+xml; charset=utf-8";
            let xml = build_sp_metadata_xml(&load_cfg_or(d)?).into_bytes();
            resp(200, ct, xml, h)
        }
        ("GET", "/auth/saml/login") => {
            let (rid, url) =
                begin_saml_authn_request(d, &load_cfg_or(d)?).map_err(|e| ej(500, e))?;
            let req_hash = hex_enc(&Sha256::digest(rid.as_bytes()));
            let sck = saml_req_cookie_header(&req_hash, r, false);
            let cc = ("Cache-Control".into(), "no-store".into());
            let h = vec![("Location".into(), url), ("Set-Cookie".into(), sck), cc];
            resp(302, "text/plain; charset=utf-8", vec![], h)
        }
        ("POST", "/auth/saml/acs") => handle_acs(d, r)?,
        ("GET", "/api/v1/auth/saml/config") => {
            enforce_admin_rbac(st, r)?;
            let cfg = load_saml_config(d).map_err(|e| ej(500, e))?;
            let j = json!({"configured": cfg.is_some(), "config": cfg});
            json_response(200, &j)
        }
        ("POST", "/api/v1/auth/saml/config") => {
            bail!(st.archived, 403, "repository is archived (read-only)");
            enforce_admin_rbac(st, r)?;
            let actor = resolve_actor(st, r).map_or_else(|| "operator".into(), |(u, _)| u);
            let cfg: SamlSpConfig = serde_json::from_slice(&r.body).map_err(|e| ej(400, e))?;
            save_saml_config(d, &cfg).map_err(|e| ej(400, e))?;
            record_audit(d, &actor, "auth.saml.config_updated", &cfg.idp_entity_id);
            json_response(200, &json!({"ok": true, "config": cfg}))
        }
        _ => return Ok(None),
    }))
}

/// Dispatch SAML 2.0 SP HTTP routes (`/auth/saml/*` and `/api/v1/auth/saml/config`).
pub fn handle_saml_route(repo: &Repository, req: &HttpRequest) -> Option<HttpResponse> {
    if !req.path.starts_with("/auth/saml/") && req.path != "/api/v1/auth/saml/config" {
        return None;
    }
    let dir = repo.common_dir();
    let store = ForgeStore::load_shared(dir);
    if store.corrupt {
        return Some(corrupt_store_json_response());
    }
    dispatch(dir, &store, req).unwrap_or_else(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};

    fn make_idp() -> (EcdsaKeyPair, SamlSpConfig) {
        let (rng, alg_s) = (SystemRandom::new(), &ECDSA_P256_SHA256_FIXED_SIGNING);
        let p8 = EcdsaKeyPair::generate_pkcs8(alg_s, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(alg_s, p8.as_ref(), &rng).unwrap();
        let mut spki = vec![
            0x30u8, 89, 48, 19, 6, 7, 42, 134, 72, 206, 61, 2, 1, 6, 8, 42, 134, 72, 206, 61, 3, 1,
            7, 3, 66, 0,
        ];
        spki.extend_from_slice(kp.public_key().as_ref());
        let cfg = SamlSpConfig {
            entity_id: "urn:arks:sp:local".into(),
            acs_url: "https://sp.local/auth/saml/acs".into(),
            idp_sso_url: "https://idp.local/sso".into(),
            idp_entity_id: "urn:idp:local".into(),
            idp_spki_der_b64: B64.encode(&spki),
            allow_jit_provisioning: true,
        };
        (kp, cfg)
    }

    fn sign_custom(
        kp: &EcdsaKeyPair,
        c: &SamlSpConfig,
        ids: [&str; 3],
        w: (i64, i64),
        name_id: &str,
        scd_attrs: &str,
    ) -> String {
        let ([id, uri, rsp_irt], nb, na) = (ids, fmt_iso(w.0), fmt_iso(w.1));
        let ns = "urn:oasis:names:tc:SAML:2.0";
        let ds = "http://www.w3.org/2000/09/xmldsig#";
        let (ie, aud) = (&c.idp_entity_id, &c.entity_id);
        let h = format!(
            "<saml:Assertion xmlns:saml=\"{ns}:assertion\" ID=\"{id}\"><saml:Issuer>{ie}</saml:Issuer>"
        );
        let t = format!(
            "<saml:Subject><saml:NameID>{name_id}</saml:NameID><saml:SubjectConfirmation><saml:SubjectConfirmationData{scd_attrs}/></saml:SubjectConfirmation></saml:Subject><saml:Conditions NotBefore=\"{nb}\" NotOnOrAfter=\"{na}\"><saml:AudienceRestriction><saml:Audience>{aud}</saml:Audience></saml:AudienceRestriction></saml:Conditions><saml:AttributeStatement><saml:Attribute Name=\"groups\"><saml:AttributeValue>eng</saml:AttributeValue></saml:Attribute></saml:AttributeStatement></saml:Assertion>"
        );
        let dig = B64.encode(Sha256::digest(format!("{h}{t}").as_bytes()));
        let si = format!(
            "<ds:SignedInfo xmlns:ds=\"{ds}\"><ds:SignatureMethod Algorithm=\"{SIG_EC256}\"/><ds:Reference URI=\"{uri}\"><ds:DigestMethod Algorithm=\"{DIG_SHA256}\"/><ds:DigestValue>{dig}</ds:DigestValue></ds:Reference></ds:SignedInfo>"
        );
        let raw_sig = kp.sign(&SystemRandom::new(), si.as_bytes()).unwrap();
        let sig = B64.encode(raw_sig.as_ref());
        format!(
            "<samlp:Response xmlns:samlp=\"{ns}:protocol\" InResponseTo=\"{rsp_irt}\">{h}<ds:Signature xmlns:ds=\"{ds}\">{si}<ds:SignatureValue>{sig}</ds:SignatureValue></ds:Signature>{t}</samlp:Response>"
        )
    }

    fn sign_r(kp: &EcdsaKeyPair, c: &SamlSpConfig, ids: [&str; 3], w: (i64, i64)) -> String {
        let scd = format!(" InResponseTo=\"{}\"", ids[2]);
        sign_custom(kp, c, ids, w, "urn:arks:user:alice", &scd)
    }

    #[test]
    fn saml_roundtrip_security_and_replay_defense() {
        let ((kp, cfg), now) = (make_idp(), now_unix());
        let w = (now - 30, now + 300);
        let xml = sign_r(&kp, &cfg, ["_a1", "#_a1", "_r1"], w);
        let v = verify_saml_response_xml(&xml, &cfg, Some("_r1"), now).unwrap();
        assert!(v.assertion_id == "_a1" && v.name_id == "urn:arks:user:alice");
        assert_eq!(v.groups, ["eng"]);
        let dup = "<saml:Assertion ID=\"_x\"></saml:Assertion></samlp:Response>";
        let bad = |x: &str| assert!(verify_saml_response_xml(x, &cfg, Some("_r1"), now).is_err());
        bad(&xml.replace("urn:arks:user:alice", "urn:arks:user:mallory"));
        bad(&xml.replace("</ds:SignatureValue>", "AA==</ds:SignatureValue>"));
        let xxe = format!("<!DOCTYPE x [<!ENTITY e SYSTEM \"file:///etc/passwd\">]>{xml}");
        bad(&xxe);
        bad(&sign_r(&kp, &cfg, ["_a1", "#_other", "_r1"], w));
        bad(&xml.replace("</samlp:Response>", dup));
        let exp = (now - 600, now - 120);
        bad(&sign_r(&kp, &cfg, ["_a2", "#_a2", "_r1"], exp));
        assert!(verify_saml_response_xml(&xml, &cfg, Some("_wrong"), now).is_err());
        // Unsigned Response/@InResponseTo without signed SubjectConfirmationData/@InResponseTo fails.
        bad(&sign_custom(
            &kp,
            &cfg,
            ["_a3", "#_a3", "_r1"],
            w,
            "urn:arks:user:alice",
            "",
        ));
        // SubjectConfirmationData/@Recipient mismatch and expired NotOnOrAfter fail.
        let bad_rec = " InResponseTo=\"_r1\" Recipient=\"https://evil.local/acs\"";
        bad(&sign_custom(
            &kp,
            &cfg,
            ["_a4", "#_a4", "_r1"],
            w,
            "urn:arks:user:alice",
            bad_rec,
        ));
        let bad_noa = format!(
            " InResponseTo=\"_r1\" Recipient=\"{}\" NotOnOrAfter=\"{}\"",
            cfg.acs_url,
            fmt_iso(now - 120)
        );
        bad(&sign_custom(
            &kp,
            &cfg,
            ["_a5", "#_a5", "_r1"],
            w,
            "urn:arks:user:alice",
            &bad_noa,
        ));
        let ok_scd = format!(
            " InResponseTo=\"_r1\" Recipient=\"{}\" NotOnOrAfter=\"{}\"",
            cfg.acs_url,
            fmt_iso(now + 120)
        );
        assert!(
            verify_saml_response_xml(
                &sign_custom(
                    &kp,
                    &cfg,
                    ["_a6", "#_a6", "_r1"],
                    w,
                    "urn:arks:user:alice",
                    &ok_scd
                ),
                &cfg,
                Some("_r1"),
                now,
            )
            .is_ok()
        );
        let rsa_spki = [0x30u8, 16, 48, 3, 6, 1, 1, 3, 9, 0, 48, 6, 2, 1, 5, 2, 1, 3];
        let exp_rsa = [0x30u8, 6, 2, 1, 5, 2, 1, 3];
        assert_eq!(extract_spki_key(&rsa_spki, true).unwrap(), &exp_rsa);

        let dir = tempfile::TempDir::new().unwrap();
        for p in ["objects", "refs/heads"] {
            std::fs::create_dir_all(dir.path().join(p)).unwrap();
        }
        std::fs::write(dir.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let repo = Repository::open(dir.path()).unwrap();
        let call = |m, p, b| handle_saml_route(&repo, &HttpRequest::new(m, p, "", b)).unwrap();

        // Read-only GET must not create enterprise_id.db as a side effect.
        let db_path = active_forge_dir(repo.common_dir()).join("enterprise_id.db");
        assert_eq!(call("GET", "/api/v1/auth/saml/config", vec![]).status, 200);
        assert_eq!(call("GET", "/auth/saml/metadata", vec![]).status, 404);
        assert!(!db_path.exists());

        // URL hardening: SSRF, userinfo, backslash, control chars, obfuscated IPv4 blocked.
        let cp = "/api/v1/auth/saml/config";
        for bad_url in [
            "https://169.254.169.254/latest",
            "https://userinfo@localhost/sso",
            "https://idp.local\\evil",
            "https://2130706433/sso",
            "https://0x7f000001/sso",
            "https://0177.0.0.1/sso",
            "https://0x7f.0.0.1/sso",
            "https://idp.local/sso\r\nX-Hdr: 1",
        ] {
            let mut bad_cfg = cfg.clone();
            bad_cfg.idp_sso_url = bad_url.into();
            assert_eq!(
                call("POST", cp, serde_json::to_vec(&bad_cfg).unwrap()).status,
                400,
                "expected 400 for {bad_url}"
            );
        }
        assert_eq!(
            call("POST", cp, serde_json::to_vec(&cfg).unwrap()).status,
            200
        );
        let meta = call("GET", "/auth/saml/metadata", vec![]);
        let ms = String::from_utf8_lossy(&meta.body);
        assert!(meta.status == 200 && ms.contains("md:EntityDescriptor"));
        let lg = call("GET", "/auth/saml/login", vec![]);
        let lh = &lg.extra_headers;
        let has_sr = lh
            .iter()
            .any(|(k, v)| k == "Location" && v.contains("SAMLRequest="));
        let has_req_ck = lh
            .iter()
            .any(|(k, v)| k == "Set-Cookie" && v.starts_with("arks_saml_req="));
        assert!(lg.status == 302 && has_sr && has_req_ck);

        let (rid, url) = begin_saml_authn_request(repo.common_dir(), &cfg).unwrap();
        assert!(url.contains("SAMLRequest="));
        let rid_ck = format!("arks_saml_req={}", hex_enc(&Sha256::digest(rid.as_bytes())));
        let signed = sign_r(&kp, &cfg, ["_a9", "#_a9", &rid], w);
        let form = format!("SAMLResponse={}", pct_enc(&B64.encode(signed.as_bytes()))).into_bytes();
        // Missing or wrong login CSRF cookie must fail closed (401).
        let acs_no_ck = HttpRequest::new("POST", "/auth/saml/acs", "", form.clone())
            .with_header("accept", "application/json");
        assert_eq!(handle_saml_route(&repo, &acs_no_ck).unwrap().status, 401);
        let mut acs_bad_ck = acs_no_ck.clone();
        acs_bad_ck.cookie = Some("arks_saml_req=0000".into());
        assert_eq!(handle_saml_route(&repo, &acs_bad_ck).unwrap().status, 401);

        let mut acs = acs_no_ck;
        acs.cookie = Some(rid_ck);
        let r = handle_saml_route(&repo, &acs).unwrap();
        assert_eq!(r.status, 200);
        assert!(
            r.extra_headers
                .iter()
                .any(|(k, v)| k == "Set-Cookie" && v.contains("arks_session="))
        );
        assert!(r.extra_headers.iter().any(|(k, v)| k == "Set-Cookie"
            && v.starts_with("arks_saml_req=;")
            && v.contains("Max-Age=0")));
        // Replay with same challenge fails 401.
        assert_eq!(handle_saml_route(&repo, &acs).unwrap().status, 401);

        // Reusing the same (issuer, assertion_id) against a brand new challenge fails 401.
        let (rid2, _) = begin_saml_authn_request(repo.common_dir(), &cfg).unwrap();
        let replayed_aid = sign_r(&kp, &cfg, ["_a9", "#_a9", &rid2], w);
        let form2 = format!(
            "SAMLResponse={}",
            pct_enc(&B64.encode(replayed_aid.as_bytes()))
        )
        .into_bytes();
        let mut acs2 = HttpRequest::new("POST", "/auth/saml/acs", "", form2)
            .with_header("accept", "application/json");
        acs2.cookie = Some(format!(
            "arks_saml_req={}",
            hex_enc(&Sha256::digest(rid2.as_bytes()))
        ));
        assert_eq!(handle_saml_route(&repo, &acs2).unwrap().status, 401);

        // P0-5: JIT user onto empty store gets least-privilege "reader" (never "admin"),
        // and duplicate username collisions resolve via bounded suffix loop.
        let st = ForgeStore::load(repo.common_dir());
        let alice = st.users.iter().find(|u| u.username == "alice").unwrap();
        assert_eq!(alice.role, "reader");

        let ext_bob = format!("saml:{}|urn:arks:user:bob", cfg.idp_entity_id);
        let h_bob = hex_enc(&Sha256::digest(ext_bob.as_bytes()));
        let col1 = format!("bob_{}", &h_bob[..6]);
        ForgeStore::update(repo.common_dir(), |s| {
            for uname in ["bob".to_string(), col1.clone()] {
                s.users.push(UserAccount {
                    username: uname,
                    password_hash: String::new(),
                    role: "reader".into(),
                    ssh_keys: vec![],
                    created_at: now,
                    totp_secret_b32: None,
                    recovery_codes: vec![],
                    external_ids: vec![],
                });
            }
        })
        .unwrap();
        let (rid3, _) = begin_saml_authn_request(repo.common_dir(), &cfg).unwrap();
        let scd3 = format!(" InResponseTo=\"{rid3}\"");
        let signed_bob = sign_custom(
            &kp,
            &cfg,
            ["_a10", "#_a10", &rid3],
            w,
            "urn:arks:user:bob",
            &scd3,
        );
        let form3 = format!(
            "SAMLResponse={}",
            pct_enc(&B64.encode(signed_bob.as_bytes()))
        )
        .into_bytes();
        let mut acs3 = HttpRequest::new("POST", "/auth/saml/acs", "", form3)
            .with_header("accept", "application/json");
        acs3.cookie = Some(format!(
            "arks_saml_req={}",
            hex_enc(&Sha256::digest(rid3.as_bytes()))
        ));
        let r3 = handle_saml_route(&repo, &acs3).unwrap();
        assert_eq!(r3.status, 200);
        let j3: Value = serde_json::from_slice(&r3.body).unwrap();
        assert_eq!(j3["username"], format!("bob_{}_2", &h_bob[..6]));
    }
}
