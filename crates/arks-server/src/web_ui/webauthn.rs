//! W3C WebAuthn Level 2 Passkey registration & auth for `arks serve` (Wave 7B).
//!
//! Bounded RFC 8949 CBOR decoder, RFC 8152 COSE_Key parser (ES256 `-7` / Ed25519 `-8`),
//! strict `rpIdHash`/`origin`/`UP`/`AT`/monotonic `signCount` checks, SQLite WAL state
//! in `<active_forge_dir>/enterprise_id.db`, hardened sessions, and audit logging.

#![forbid(unsafe_code)]

use super::sqlite_compat::{
    self, Connection, ErrorCode, OpenFlags, OptionalExtension as _, Transaction,
    TransactionBehavior, params,
};
use super::{
    admin_2fa::record_audit,
    auth_api::{
        SESSION_ABS_SECS, audit_req_meta, corrupt_store_json_response, csprng_bytes, ct_str_eq,
        enforce_pat_scope, generate_token, hash_session_token, is_login_rate_limited_for,
        json_response, record_login_failure_for, resolve_actor, session_cookie_header,
        verify_csrf_if_mutating,
    },
    store::{ForgeStore, SessionRecord, active_forge_dir, now_unix},
};
use crate::http::{HttpRequest, HttpResponse};
use arks_net::ipv6::parse_authority_host_port;
use arks_repo::Repository;
use base64::{Engine as _, engine::general_purpose as b64gp};
use ed25519_dalek::{Signature as Ed25519Signature, VerifyingKey};
use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    fmt::Display,
    path::Path,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq as _;

const MAX_CBOR: usize = 64 * 1024;
const MAX_DEPTH: usize = 16;
const MAX_ITEMS: usize = 4096;
const CHAL_TTL: i64 = 300;
const MAX_ACTIVE_CHALLENGES: i64 = 4096;
const COSE_ES256: i64 = -7;
const COSE_EDDSA: i64 = -8;
const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;
const FLAG_ED: u8 = 0x80;
const INIT_SQL: &str = "PRAGMA busy_timeout=10000;PRAGMA journal_mode=WAL;PRAGMA synchronous=NORMAL;PRAGMA foreign_keys=ON;CREATE TABLE IF NOT EXISTS webauthn_challenges(challenge_b64 TEXT PRIMARY KEY,kind TEXT NOT NULL,username TEXT,rp_id TEXT NOT NULL,origin TEXT NOT NULL,expires_at INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS webauthn_credentials(credential_id_b64 TEXT PRIMARY KEY,username TEXT NOT NULL,label TEXT NOT NULL,cose_alg INTEGER NOT NULL,public_key_bytes BLOB NOT NULL,sign_count INTEGER NOT NULL,created_at INTEGER NOT NULL,last_used_at INTEGER NOT NULL,rp_id TEXT NOT NULL DEFAULT '');CREATE INDEX IF NOT EXISTS idx_webauthn_creds_user ON webauthn_credentials(username);";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CborVal {
    Uint(u64),
    NegInt(i128),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<CborVal>),
    Map(Vec<(CborVal, CborVal)>),
    Bool(bool),
    Null,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CosePublicKey {
    pub alg: i64,
    pub key_bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct WebAuthnExpected<'a> {
    pub challenge_b64: &'a str,
    pub rp_id: &'a str,
    pub origin: &'a str,
}

#[derive(Clone, Copy, Debug)]
pub struct WebAuthnStoredKey<'a> {
    pub cose_alg: i64,
    pub public_key_bytes: &'a [u8],
    pub sign_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRegistration {
    pub credential_id_b64: String,
    pub aaguid: [u8; 16],
    pub cose_alg: i64,
    pub public_key_bytes: Vec<u8>,
    pub sign_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAuthnCredentialRecord {
    pub credential_id_b64: String,
    pub username: String,
    pub label: String,
    pub cose_alg: i64,
    pub sign_count: u32,
    pub created_at: i64,
    pub last_used_at: i64,
}

type ApiRes = Result<HttpResponse, HttpResponse>;
type OptRes = Result<Option<HttpResponse>, HttpResponse>;
type ChalRow = (String, Option<String>, String, String);
type CredRow = (String, String, i64, Vec<u8>, u32, String);

enum DbErr {
    Sql(sqlite_compat::Error),
    Msg(String),
}
impl From<sqlite_compat::Error> for DbErr {
    fn from(e: sqlite_compat::Error) -> Self {
        Self::Sql(e)
    }
}

fn er<T>(m: impl Display) -> Result<T, String> {
    Err(m.to_string())
}
fn ej(st: u16, m: impl Display) -> HttpResponse {
    json_response(st, &json!({"ok": false, "error": m.to_string()}))
}
fn jstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}
fn mk_exp<'a>(c: &'a str, r: &'a str, o: &'a str) -> WebAuthnExpected<'a> {
    WebAuthnExpected {
        challenge_b64: c,
        rp_id: r,
        origin: o,
    }
}
fn mk_sk(a: i64, k: &[u8], s: u32) -> WebAuthnStoredKey<'_> {
    WebAuthnStoredKey {
        cose_alg: a,
        public_key_bytes: k,
        sign_count: s,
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
    ($c:expr, db $m:expr) => {
        if $c {
            return Err(DbErr::Msg($m.into()));
        }
    };
}

fn is_busy_sql(e: &sqlite_compat::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    ) || matches!(e, sqlite_compat::Error::SqliteFailure(x, _) if matches!(x.extended_code & 0xff, 5 | 6))
}

fn with_busy_retry<T>(
    d: &Path,
    mut f: impl FnMut(&mut Connection) -> Result<T, DbErr>,
) -> Result<T, String> {
    let p = active_forge_dir(d).join("enterprise_id.db");
    let (dl, mut n) = (Instant::now() + Duration::from_secs(15), 0u32);
    loop {
        let r = (|| -> Result<T, DbErr> {
            if let Some(par) = p.parent() {
                std::fs::create_dir_all(par).map_err(|e| DbErr::Msg(format!("dir: {e}")))?;
            }
            let mut c = Connection::open(&p)?;
            c.busy_timeout(Duration::from_millis(10_000))?;
            c.execute_batch(INIT_SQL)?;
            if let Err(e) = c.execute(
                "ALTER TABLE webauthn_credentials ADD COLUMN rp_id TEXT NOT NULL DEFAULT ''",
                [],
            ) && !e
                .to_string()
                .to_ascii_lowercase()
                .contains("duplicate column name")
            {
                return Err(DbErr::Sql(e));
            }
            f(&mut c)
        })();
        match r {
            Ok(v) => return Ok(v),
            Err(DbErr::Sql(e)) if n < 128 && Instant::now() < dl => {
                bail!(!is_busy_sql(&e), format!("webauthn db: {e}"));
                std::thread::sleep(Duration::from_millis(2u64 << n.min(5)));
                n += 1;
            }
            Err(DbErr::Sql(e)) => return er(format!("webauthn db: {e}")),
            Err(DbErr::Msg(m)) => return Err(m),
        }
    }
}

fn with_readonly_conn<T>(
    d: &Path,
    mut default: impl FnMut() -> T,
    mut f: impl FnMut(&Connection) -> Result<T, DbErr>,
) -> Result<T, String> {
    let p = active_forge_dir(d).join("enterprise_id.db");
    if !p.is_file() {
        return Ok(default());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let (dl, mut n) = (Instant::now() + Duration::from_secs(15), 0u32);
    loop {
        let r = (|| -> Result<T, DbErr> {
            let mut c = Connection::open_with_flags(&p, flags)?;
            c.busy_timeout(Duration::from_millis(10_000))?;
            f(&c)
        })();
        match r {
            Ok(v) => return Ok(v),
            Err(DbErr::Sql(e)) if e.to_string().contains("no such table") => return Ok(default()),
            Err(DbErr::Sql(e)) if n < 128 && Instant::now() < dl => {
                bail!(!is_busy_sql(&e), format!("webauthn db: {e}"));
                std::thread::sleep(Duration::from_millis(2u64 << n.min(5)));
                n += 1;
            }
            Err(DbErr::Sql(e)) => return er(format!("webauthn db: {e}")),
            Err(DbErr::Msg(m)) => return Err(m),
        }
    }
}

fn q_ro500<T>(
    d: &Path,
    default: impl FnMut() -> T,
    f: impl FnMut(&Connection) -> Result<T, DbErr>,
) -> Result<T, HttpResponse> {
    with_readonly_conn(d, default, f).map_err(|e| ej(500, e))
}

fn tx<T>(d: &Path, mut f: impl FnMut(&Transaction<'_>) -> Result<T, DbErr>) -> Result<T, String> {
    with_busy_retry(d, |c| {
        let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&t)?;
        t.commit()?;
        Ok(out)
    })
}

fn b64url(data: &[u8]) -> String {
    b64gp::URL_SAFE_NO_PAD.encode(data)
}
fn dec_b64(raw: &str) -> Result<Vec<u8>, String> {
    use b64gp::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    let s = raw.trim();
    bail!(s.is_empty() || s.len() > MAX_CBOR * 2, "bad b64 len");
    let engs = [&URL_SAFE_NO_PAD, &URL_SAFE, &STANDARD_NO_PAD, &STANDARD];
    engs.iter()
        .find_map(|e| e.decode(s).ok())
        .ok_or_else(|| "invalid base64".into())
}

// --- Pure-Rust bounded RFC 8949 CBOR decoder & RFC 8152 COSE_Key parser ---

fn cbor_arg(d: &[u8], pos: &mut usize, ai: u8) -> Result<u64, String> {
    match ai {
        0..=23 => Ok(u64::from(ai)),
        24..=27 => {
            let n = 1usize << (ai - 24);
            let s = d.get(*pos..*pos + n).ok_or("truncated cbor int")?;
            *pos += n;
            Ok(s.iter().fold(0u64, |a, &b| (a << 8) | u64::from(b)))
        }
        _ => er("unsupported cbor info"),
    }
}

fn cbor_inner(d: &[u8], pos: &mut usize, depth: usize) -> Result<CborVal, String> {
    bail!(depth > MAX_DEPTH, "cbor nesting depth exceeded");
    let head = *d.get(*pos).ok_or("unexpected end of cbor")?;
    *pos += 1;
    let (maj, ai) = (head >> 5, head & 0x1f);
    match maj {
        0 => Ok(CborVal::Uint(cbor_arg(d, pos, ai)?)),
        1 => Ok(CborVal::NegInt(-1i128 - i128::from(cbor_arg(d, pos, ai)?))),
        2 | 3 => {
            let len = usize::try_from(cbor_arg(d, pos, ai)?).map_err(|_| "cbor len")?;
            let end = pos.checked_add(len).ok_or("cbor overflow")?;
            let sl = d.get(*pos..end).ok_or("truncated cbor string")?;
            *pos = end;
            if maj == 2 {
                Ok(CborVal::Bytes(sl.to_vec()))
            } else {
                let s = std::str::from_utf8(sl).map_err(|_| "bad UTF-8")?;
                Ok(CborVal::Text(s.into()))
            }
        }
        4 | 5 => {
            let n = usize::try_from(cbor_arg(d, pos, ai)?).map_err(|_| "cbor len")?;
            let mult = if maj == 5 { 2usize } else { 1 };
            let oob = n > MAX_ITEMS || n.saturating_mul(mult) > d.len().saturating_sub(*pos);
            bail!(oob, "cbor container exceeds bounds");
            if maj == 4 {
                let v = (0..n)
                    .map(|_| cbor_inner(d, pos, depth + 1))
                    .collect::<Result<_, _>>()?;
                Ok(CborVal::Array(v))
            } else {
                let mut m = Vec::with_capacity(n);
                for _ in 0..n {
                    let k = cbor_inner(d, pos, depth + 1)?;
                    m.push((k, cbor_inner(d, pos, depth + 1)?));
                }
                Ok(CborVal::Map(m))
            }
        }
        6 => {
            let _ = cbor_arg(d, pos, ai)?;
            cbor_inner(d, pos, depth + 1)
        }
        7 if ai == 20 => Ok(CborVal::Bool(false)),
        7 if ai == 21 => Ok(CborVal::Bool(true)),
        7 if ai == 22 || ai == 23 => Ok(CborVal::Null),
        _ => er("unsupported cbor simple/major"),
    }
}

pub fn decode_cbor_prefix(data: &[u8]) -> Result<(CborVal, usize), String> {
    bail!(data.is_empty() || data.len() > MAX_CBOR, "cbor size");
    let mut pos = 0usize;
    let val = cbor_inner(data, &mut pos, 0)?;
    Ok((val, pos))
}

pub fn decode_cbor(data: &[u8]) -> Result<CborVal, String> {
    let (val, n) = decode_cbor_prefix(data)?;
    bail!(n != data.len(), "trailing cbor bytes");
    Ok(val)
}

fn cbor_get<'a>(m: &'a [(CborVal, CborVal)], key: &CborVal) -> Option<&'a CborVal> {
    m.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}
fn cbor_i64(v: &CborVal) -> Option<i64> {
    match v {
        CborVal::Uint(u) => i64::try_from(*u).ok(),
        CborVal::NegInt(n) => i64::try_from(*n).ok(),
        _ => None,
    }
}

pub fn parse_cose_key(cbor: &CborVal) -> Result<CosePublicKey, String> {
    let CborVal::Map(m) = cbor else {
        return er("COSE_Key must be a map");
    };
    let gi = |k, nm| {
        cbor_get(m, &k)
            .and_then(cbor_i64)
            .ok_or_else(|| format!("no {nm}"))
    };
    let kty = gi(CborVal::Uint(1), "kty")?;
    let alg = gi(CborVal::Uint(3), "alg")?;
    let crv = gi(CborVal::NegInt(-1), "crv")?;
    let Some(CborVal::Bytes(x)) = cbor_get(m, &CborVal::NegInt(-2)) else {
        return er("COSE_Key missing x");
    };
    match alg {
        COSE_ES256 => {
            bail!(kty != 2 || crv != 1, "ES256 requires kty=2, crv=1");
            let Some(CborVal::Bytes(y)) = cbor_get(m, &CborVal::NegInt(-3)) else {
                return er("ES256 missing y");
            };
            bail!(x.len() != 32 || y.len() != 32, "ES256 coords != 32B");
            let mut key_bytes = Vec::with_capacity(65);
            key_bytes.push(0x04);
            key_bytes.extend_from_slice(x);
            key_bytes.extend_from_slice(y);
            Ok(CosePublicKey {
                alg: COSE_ES256,
                key_bytes,
            })
        }
        COSE_EDDSA => {
            bail!(kty != 1 || crv != 6, "EdDSA requires kty=1, crv=6");
            let pk: [u8; 32] = x.as_slice().try_into().map_err(|_| "Ed25519 pk != 32B")?;
            VerifyingKey::from_bytes(&pk).map_err(|_| "invalid Ed25519 key")?;
            Ok(CosePublicKey {
                alg: COSE_EDDSA,
                key_bytes: pk.to_vec(),
            })
        }
        other => er(format!("unsupported COSE alg: {other}")),
    }
}

// --- W3C WebAuthn Level 2 verification ---

fn verify_client_data(cdj: &[u8], kind: &str, exp: WebAuthnExpected<'_>) -> Result<(), String> {
    bail!(cdj.is_empty() || cdj.len() > MAX_CBOR, "cdj size");
    let v: Value = serde_json::from_slice(cdj).map_err(|e| format!("bad cdj: {e}"))?;
    bail!(jstr(&v, "type") != Some(kind), "type mismatch");
    let ch = jstr(&v, "challenge").ok_or("missing challenge")?;
    bail!(!ct_str_eq(ch, exp.challenge_b64), "challenge mismatch");
    bail!(jstr(&v, "origin") != Some(exp.origin), "origin mismatch");
    let xo = v.get("crossOrigin").and_then(Value::as_bool);
    bail!(xo == Some(true), "crossOrigin rejected");
    Ok(())
}

fn verify_auth_hdr(ad: &[u8], rp_id: &str) -> Result<(u8, u32), String> {
    bail!(ad.len() < 37, "authenticatorData < 37 bytes");
    let h = Sha256::digest(rp_id.as_bytes());
    let ok = bool::from(ad[0..32].ct_eq(h.as_slice()));
    bail!(!ok, "authenticatorData rpIdHash mismatch");
    bail!(ad[32] & FLAG_UP == 0, "missing UP bit");
    Ok((ad[32], u32::from_be_bytes([ad[33], ad[34], ad[35], ad[36]])))
}

pub fn verify_registration_response(
    client_data_json: &[u8],
    attestation_object_cbor: &[u8],
    expected: WebAuthnExpected<'_>,
) -> Result<VerifiedRegistration, String> {
    verify_client_data(client_data_json, "webauthn.create", expected)?;
    let CborVal::Map(entries) = decode_cbor(attestation_object_cbor)? else {
        return er("attestationObject must be map");
    };
    let Some(CborVal::Bytes(ad)) = cbor_get(&entries, &CborVal::Text("authData".into())) else {
        return er("attestationObject missing authData");
    };
    let (flags, sign_count) = verify_auth_hdr(ad, expected.rp_id)?;
    bail!(flags & FLAG_AT == 0 || ad.len() < 55, "no AT bit");
    let mut aaguid = [0u8; 16];
    aaguid.copy_from_slice(&ad[37..53]);
    let clen = usize::from(u16::from_be_bytes([ad[53], ad[54]]));
    let bad_c = clen == 0 || clen > 1023 || 55 + clen >= ad.len();
    bail!(bad_c, "invalid credentialId length");
    let cose_sl = &ad[55 + clen..];
    let (cose_val, used) = decode_cbor_prefix(cose_sl)?;
    let trail = flags & FLAG_ED == 0 && used != cose_sl.len();
    bail!(trail, "trailing bytes after COSE key");
    let cose = parse_cose_key(&cose_val)?;
    Ok(VerifiedRegistration {
        credential_id_b64: b64url(&ad[55..55 + clen]),
        aaguid,
        cose_alg: cose.alg,
        public_key_bytes: cose.key_bytes,
        sign_count,
    })
}

pub fn verify_authentication_response(
    client_data_json: &[u8],
    authenticator_data: &[u8],
    signature: &[u8],
    expected: WebAuthnExpected<'_>,
    stored: WebAuthnStoredKey<'_>,
) -> Result<u32, String> {
    verify_client_data(client_data_json, "webauthn.get", expected)?;
    let (_, new_sc) = verify_auth_hdr(authenticator_data, expected.rp_id)?;
    let cloned = (stored.sign_count > 0 || new_sc > 0) && new_sc <= stored.sign_count;
    bail!(cloned, "cloned authenticator: non-monotonic signCount");
    let mut msg = Vec::with_capacity(authenticator_data.len() + 32);
    msg.extend_from_slice(authenticator_data);
    msg.extend_from_slice(&Sha256::digest(client_data_json));
    match stored.cose_alg {
        COSE_ES256 => {
            let bad = stored.public_key_bytes.len() != 65 || stored.public_key_bytes[0] != 0x04;
            bail!(bad, "malformed ES256 key");
            let pk = UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, stored.public_key_bytes);
            pk.verify(&msg, signature)
                .map_err(|_| "ES256 signature failed")?;
        }
        COSE_EDDSA => {
            let pk: [u8; 32] = stored
                .public_key_bytes
                .try_into()
                .map_err(|_| "Ed25519 pk")?;
            let vk = VerifyingKey::from_bytes(&pk).map_err(|_| "bad Ed25519 pk")?;
            let sig: [u8; 64] = signature.try_into().map_err(|_| "Ed25519 sig")?;
            let s = Ed25519Signature::from_bytes(&sig);
            vk.verify_strict(&msg, &s)
                .map_err(|_| "Ed25519 signature failed")?;
        }
        other => return er(format!("unsupported COSE alg: {other}")),
    }
    Ok(new_sc)
}

// --- SQLite WAL & HTTP REST API ---

fn save_chal(d: &Path, k: &str, u: Option<&str>, ro: (&str, &str)) -> Result<String, HttpResponse> {
    let (chal, now) = (b64url(&csprng_bytes(32)), now_unix());
    let qd = "DELETE FROM webauthn_challenges WHERE expires_at<=?1";
    let qc = "SELECT COUNT(*) FROM webauthn_challenges";
    let qe = "DELETE FROM webauthn_challenges WHERE challenge_b64 IN (SELECT challenge_b64 FROM webauthn_challenges ORDER BY expires_at ASC LIMIT ?1)";
    let qi = "INSERT INTO webauthn_challenges(challenge_b64,kind,username,rp_id,origin,expires_at) VALUES(?1,?2,?3,?4,?5,?6)";
    tx(d, |t| {
        t.execute(qd, params![now])?;
        let cnt: i64 = t.query_row(qc, [], |r| r.get(0))?;
        if cnt >= MAX_ACTIVE_CHALLENGES {
            t.execute(qe, params![cnt - MAX_ACTIVE_CHALLENGES + 1])?;
        }
        t.execute(qi, params![chal, k, u, ro.0, ro.1, now + CHAL_TTL])?;
        Ok(())
    })
    .map_err(|e| ej(500, e))?;
    Ok(chal)
}

fn load_chal(d: &Path, chal: &str, k: &str, now: i64) -> Result<Option<ChalRow>, HttpResponse> {
    let q = "SELECT challenge_b64,username,rp_id,origin FROM webauthn_challenges WHERE challenge_b64=?1 AND kind=?2 AND expires_at>?3";
    q_ro500(
        d,
        || None,
        |c| {
            let r = c.query_row(q, params![chal, k, now], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            });
            Ok(r.optional()?)
        },
    )
}

fn load_cred(d: &Path, cid: &str) -> Result<Option<CredRow>, HttpResponse> {
    fn map_cred_row(r: &sqlite_compat::Row<'_>) -> sqlite_compat::Result<CredRow> {
        let sc = u32::try_from(r.get::<_, i64>(4)?).unwrap_or(u32::MAX);
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, sc, r.get(5)?))
    }
    let q = "SELECT credential_id_b64,username,cose_alg,public_key_bytes,sign_count,rp_id FROM webauthn_credentials WHERE credential_id_b64=?1";
    let q_legacy = "SELECT credential_id_b64,username,cose_alg,public_key_bytes,sign_count,'' FROM webauthn_credentials WHERE credential_id_b64=?1";
    q_ro500(
        d,
        || None,
        |c| match c.query_row(q, params![cid], map_cred_row) {
            Ok(v) => Ok(Some(v)),
            Err(sqlite_compat::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) if e.to_string().contains("no such column") => Ok(c
                .query_row(q_legacy, params![cid], map_cred_row)
                .optional()?),
            Err(e) => Err(DbErr::Sql(e)),
        },
    )
}

fn list_creds(d: &Path, user: &str) -> Result<Vec<WebAuthnCredentialRecord>, HttpResponse> {
    let q = "SELECT credential_id_b64,username,label,cose_alg,sign_count,created_at,last_used_at FROM webauthn_credentials WHERE username=?1 ORDER BY created_at ASC";
    q_ro500(d, Vec::new, |c| {
        let mut s = c.prepare(q)?;
        let rows = s.query_map(params![user], |r| {
            Ok(WebAuthnCredentialRecord {
                credential_id_b64: r.get(0)?,
                username: r.get(1)?,
                label: r.get(2)?,
                cose_alg: r.get(3)?,
                sign_count: u32::try_from(r.get::<_, i64>(4)?).unwrap_or(u32::MAX),
                created_at: r.get(5)?,
                last_used_at: r.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(DbErr::from)
    })
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn fmt_origin(sch: &str, host_lo: &str, port: Option<u16>) -> String {
    let h = if host_lo.contains(':') {
        format!("[{host_lo}]")
    } else {
        host_lo.to_string()
    };
    let default_port = if sch == "https" { 443 } else { 80 };
    match port {
        Some(p) if p != default_port => format!("{sch}://{h}:{p}"),
        _ => format!("{sch}://{h}"),
    }
}

fn parse_strict_authority(raw: &str) -> Result<(String, Option<u16>), HttpResponse> {
    let t = raw.trim();
    let bad = t.is_empty()
        || t.chars()
            .any(|c| c.is_whitespace() || c.is_control() || "@/\\?#".contains(c));
    bail!(bad, 400, "invalid Host or authority");
    let (host, port) =
        parse_authority_host_port(t).map_err(|_| ej(400, "invalid Host or authority"))?;
    let lo = host.to_ascii_lowercase();
    bail!(lo.is_empty(), 400, "empty host");
    Ok((lo, port))
}

fn parse_strict_origin(raw: &str, allow_path: bool) -> Result<(String, String), HttpResponse> {
    let t = raw.trim();
    let bad = t.is_empty()
        || t.chars()
            .any(|c| c.is_whitespace() || c.is_control() || "@\\".contains(c));
    bail!(bad, 400, "invalid WebAuthn origin");
    let (sch, rest) = match t.split_once("://") {
        Some(("https", r)) => ("https", r),
        Some(("http", r)) => ("http", r),
        _ => return Err(ej(400, "invalid WebAuthn origin scheme")),
    };
    let auth = if allow_path {
        rest.split(['/', '?', '#']).next().unwrap_or("")
    } else {
        rest.trim_end_matches('/')
    };
    let (lo, port) = parse_strict_authority(auth)?;
    Ok((lo.clone(), fmt_origin(sch, &lo, port)))
}

fn derive_rp_with(
    req: &HttpRequest,
    env_rp_id: Option<&str>,
    env_origin: Option<&str>,
    env_public_url: Option<&str>,
) -> Result<(String, String), HttpResponse> {
    let cfg_rp = env_rp_id.map(str::trim).filter(|s| !s.is_empty());
    let cfg_orig = env_origin.map(str::trim).filter(|s| !s.is_empty());
    let cfg_pub = env_public_url.map(str::trim).filter(|s| !s.is_empty());
    if let Some(raw_orig) = cfg_orig.or(cfg_pub) {
        let (orig_host, origin) = parse_strict_origin(raw_orig, cfg_orig.is_none())?;
        if let Some(raw_rp) = cfg_rp {
            let (rp, port) = parse_strict_authority(raw_rp)?;
            bail!(port.is_some(), 400, "WebAuthn RP ID must not include port");
            let matches_domain = orig_host == rp || orig_host.ends_with(&format!(".{rp}"));
            bail!(!matches_domain, 400, "WebAuthn RP ID does not match origin");
            return Ok((rp, origin));
        }
        return Ok((orig_host, origin));
    }
    if let Some(raw_rp) = cfg_rp {
        let (rp, port) = parse_strict_authority(raw_rp)?;
        bail!(port.is_some(), 400, "WebAuthn RP ID must not include port");
        let sch = if req.is_https() { "https" } else { "http" };
        let origin = fmt_origin(sch, &rp, None);
        return Ok((rp, origin));
    }
    let raw_host = req
        .host
        .as_deref()
        .ok_or_else(|| ej(400, "missing Host header"))?;
    let (lo, port) = parse_strict_authority(raw_host)?;
    let sch = if req.is_https() { "https" } else { "http" };
    Ok((lo.clone(), fmt_origin(sch, &lo, port)))
}

fn derive_rp(req: &HttpRequest) -> Result<(String, String), HttpResponse> {
    let rp = env_non_empty("ARKS_WEBAUTHN_RP_ID");
    let orig = env_non_empty("ARKS_WEBAUTHN_ORIGIN");
    let pub_url = env_non_empty("ARKS_PUBLIC_URL");
    derive_rp_with(req, rp.as_deref(), orig.as_deref(), pub_url.as_deref())
}

fn interactive_write_actor(
    store: &ForgeStore,
    req: &HttpRequest,
) -> Result<(String, String), HttpResponse> {
    bail!(store.archived, 403, "repository is archived (read-only)");
    if req.authorization.is_some() || req.header("authorization").is_some() {
        return Err(ej(
            403,
            "interactive cookie session required for passkey registration",
        ));
    }
    verify_csrf_if_mutating(store, req)?;
    resolve_actor(store, req).ok_or_else(|| ej(401, "authentication required"))
}

fn delete_write_actor(
    store: &ForgeStore,
    req: &HttpRequest,
) -> Result<(String, String), HttpResponse> {
    bail!(store.archived, 403, "repository is archived (read-only)");
    verify_csrf_if_mutating(store, req)?;
    if req.authorization.is_some() {
        enforce_pat_scope(store, req, "admin")?;
    }
    resolve_actor(store, req).ok_or_else(|| ej(401, "authentication required"))
}

fn b64_f(body: &Value, k: &str) -> Result<Vec<u8>, HttpResponse> {
    let s = jstr(body, k).ok_or_else(|| ej(400, format!("missing {k}")))?;
    dec_b64(s).map_err(|e| ej(400, e))
}
fn cdj_chal(cdj: &[u8]) -> Result<String, HttpResponse> {
    let v: Value = serde_json::from_slice(cdj).map_err(|e| ej(400, e))?;
    let c = jstr(&v, "challenge").filter(|s| !s.is_empty());
    c.map(String::from)
        .ok_or_else(|| ej(400, "missing challenge"))
}

fn reg_finish(d: &Path, st: &ForgeStore, req: &HttpRequest) -> ApiRes {
    let (user, _) = interactive_write_actor(st, req)?;
    let (req_rp, req_orig) = derive_rp(req)?;
    let body: Value = serde_json::from_slice(&req.body).map_err(|_| ej(400, "invalid JSON"))?;
    let cdj = b64_f(&body, "clientDataJSON")?;
    let att = b64_f(&body, "attestationObject")?;
    let (chal, now) = (cdj_chal(&cdj)?, now_unix());
    let (pc, _, rp, orig) = load_chal(d, &chal, "register", now)?
        .filter(|c| c.1.as_deref() == Some(user.as_str()))
        .ok_or_else(|| ej(401, "registration challenge invalid or expired"))?;
    if !ct_str_eq(&req_rp, &rp) || !ct_str_eq(&req_orig, &orig) {
        return Err(ej(401, "WebAuthn RP ID or origin mismatch"));
    }
    let reg = verify_registration_response(&cdj, &att, mk_exp(&pc, &rp, &orig))
        .map_err(|e| ej(400, e))?;
    let raw_l = jstr(&body, "label").unwrap_or("passkey");
    let lbl: String = raw_l.chars().filter(|c| !c.is_control()).take(64).collect();
    let label = if lbl.trim().is_empty() {
        "passkey"
    } else {
        lbl.trim()
    };
    let sc = i64::from(reg.sign_count);
    tx(d, |t| {
        let q1 = "DELETE FROM webauthn_challenges WHERE expires_at<=?1";
        let q2 = "DELETE FROM webauthn_challenges WHERE challenge_b64=?1 AND kind='register' AND username=?2 AND expires_at>?3";
        let q3 = "SELECT COUNT(*) FROM webauthn_credentials WHERE credential_id_b64=?1";
        let q4 = "INSERT INTO webauthn_credentials(credential_id_b64,username,label,cose_alg,public_key_bytes,sign_count,created_at,last_used_at,rp_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)";
        t.execute(q1, params![now])?;
        bail!(t.execute(q2, params![pc, user, now])? != 1, db "challenge consumed");
        let dup: i64 = t.query_row(q3, params![reg.credential_id_b64], |r| r.get(0))?;
        bail!(dup > 0, db "credential already registered");
        t.execute(
            q4,
            params![reg.credential_id_b64, user, label, reg.cose_alg, reg.public_key_bytes, sc, now, now, rp],
        )?;
        Ok(())
    })
    .map_err(|e| ej(if e.contains("already registered") { 409 } else { 401 }, e))?;
    let meta = format!("cred={} alg={}", reg.credential_id_b64, reg.cose_alg);
    record_audit(d, &user, "auth.webauthn.register", &meta);
    let cv = json!({"credential_id_b64": reg.credential_id_b64, "label": label, "cose_alg": reg.cose_alg, "sign_count": reg.sign_count});
    Ok(json_response(201, &json!({"ok": true, "credential": cv})))
}

fn rate_limited_429() -> HttpResponse {
    let mut r = ej(429, "too many failed WebAuthn login attempts");
    r.extra_headers.push(("Retry-After".into(), "60".into()));
    r
}

fn login_finish(dir: &Path, st: &ForgeStore, req: &HttpRequest) -> ApiRes {
    let (req_rp, req_orig) = derive_rp(req)?;
    let body: Value = serde_json::from_slice(&req.body).map_err(|_| ej(400, "invalid JSON"))?;
    let cid = jstr(&body, "credentialId").ok_or_else(|| ej(400, "missing credentialId"))?;
    let cdj = b64_f(&body, "clientDataJSON")?;
    let ad = b64_f(&body, "authenticatorData")?;
    let sig = b64_f(&body, "signature")?;
    let (chal, now) = (cdj_chal(&cdj)?, now_unix());
    let client_ip = req.client_ip().unwrap_or("");
    let cred_rate_key = format!("webauthn:cred:{cid}");
    if is_login_rate_limited_for(client_ip, &cred_rate_key) {
        return Err(rate_limited_429());
    }
    let Some((id, user, alg, pk, sc, cred_rp_id)) = load_cred(dir, cid)? else {
        record_login_failure_for(client_ip, &cred_rate_key);
        return Err(ej(401, "unknown cred"));
    };
    let user_rate_key = format!("webauthn:{user}");
    if is_login_rate_limited_for(client_ip, &user_rate_key) {
        return Err(rate_limited_429());
    }
    let record_fail = || {
        record_login_failure_for(client_ip, &cred_rate_key);
        record_login_failure_for(client_ip, &user_rate_key);
    };
    let Some((pc, _, rp, orig)) = load_chal(dir, &chal, "login", now)?
        .filter(|c| c.1.is_none() || c.1.as_deref() == Some(user.as_str()))
    else {
        record_fail();
        return Err(ej(401, "login challenge invalid or expired"));
    };
    if !ct_str_eq(&cred_rp_id, &rp) || !ct_str_eq(&req_rp, &rp) || !ct_str_eq(&req_orig, &orig) {
        record_fail();
        return Err(ej(401, "WebAuthn RP ID or origin mismatch"));
    }
    let require_uv = st
        .users
        .iter()
        .find(|u| u.username == user)
        .is_some_and(|u| u.totp_secret_b32.is_some());
    if require_uv && (ad.len() < 37 || ad[32] & FLAG_UV == 0) {
        record_fail();
        return Err(ej(
            401,
            "user verification (UV) required for 2FA-protected account",
        ));
    }
    let (exp, sk) = (mk_exp(&pc, &rp, &orig), mk_sk(alg, &pk, sc));
    let new_sc = match verify_authentication_response(&cdj, &ad, &sig, exp, sk) {
        Ok(v) => v,
        Err(e) => {
            record_fail();
            return Err(ej(401, e));
        }
    };
    if let Err(e) = tx(dir, |t| {
        let q1 = "DELETE FROM webauthn_challenges WHERE expires_at<=?1";
        let q2 = "DELETE FROM webauthn_challenges WHERE challenge_b64=?1 AND kind='login' AND expires_at>?2";
        let q3 = "UPDATE webauthn_credentials SET sign_count=?1,last_used_at=?2 WHERE credential_id_b64=?3 AND sign_count=?4";
        t.execute(q1, params![now])?;
        bail!(t.execute(q2, params![pc, now])? != 1, db "login challenge replayed");
        let n = t.execute(q3, params![i64::from(new_sc), now, id, i64::from(sc)])?;
        bail!(n != 1, db "concurrent signCount update");
        Ok(())
    }) {
        record_fail();
        return Err(ej(401, e));
    }
    let mut store = ForgeStore::lock_mut(dir);
    if store.corrupt {
        return Err(corrupt_store_json_response());
    }
    let Some(acct) = store.users.iter().find(|u| u.username == user) else {
        record_fail();
        return Err(ej(401, "account no longer exists"));
    };
    if acct.totp_secret_b32.is_some() && (ad.len() < 37 || ad[32] & FLAG_UV == 0) {
        record_fail();
        return Err(ej(
            401,
            "user verification (UV) required for 2FA-protected account",
        ));
    }
    let (tok, csrf) = (generate_token("arks_sess_"), generate_token("csrf_"));
    store.sessions.push(SessionRecord {
        token: hash_session_token(&tok),
        username: user.clone(),
        csrf_token: csrf,
        expires_at: now + SESSION_ABS_SECS,
        last_seen_at: now,
    });
    store
        .commit()
        .map_err(|e| ej(500, format!("commit: {e}")))?;
    let meta = format!("cred={id} {}", audit_req_meta(req));
    record_audit(dir, &user, "auth.webauthn.login", &meta);
    let out = json!({"ok": true, "username": user, "sign_count": new_sc});
    let mut r = json_response(200, &out);
    let ck = session_cookie_header(&tok, req, false);
    r.extra_headers.push(("Set-Cookie".into(), ck));
    r.extra_headers
        .push(("Cache-Control".into(), "no-store".into()));
    Ok(r)
}

fn dispatch(d: &Path, st: &ForgeStore, r: &HttpRequest, sub: &str) -> OptRes {
    Ok(Some(match (r.method.as_str(), sub) {
        ("POST", "register/begin") => {
            let ((u, _), (rp, orig)) = (interactive_write_actor(st, r)?, derive_rp(r)?);
            let chal = save_chal(d, "register", Some(&u), (&rp, &orig))?;
            let algs = json!([{"type": "public-key", "alg": COSE_ES256}, {"type": "public-key", "alg": COSE_EDDSA}]);
            let usr = json!({"id": b64url(u.as_bytes()), "name": u, "displayName": u});
            let body = json!({"challenge": chal, "rp": {"id": rp, "name": "arks"}, "user": usr, "pubKeyCredParams": algs, "timeout": CHAL_TTL * 1000, "attestation": "none", "origin": orig});
            json_response(200, &body)
        }
        ("POST", "register/finish") => reg_finish(d, st, r)?,
        ("POST", "login/begin") => {
            let b: Value = serde_json::from_slice(&r.body).unwrap_or_default();
            let u = jstr(&b, "username")
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let hide_creds = st.is_private() && resolve_actor(st, r).is_none();
            let cs = if hide_creds {
                Vec::new()
            } else {
                u.and_then(|n| list_creds(d, n).ok()).unwrap_or_default()
            };
            let mk = |c: WebAuthnCredentialRecord| json!({"type": "public-key", "id": c.credential_id_b64});
            let allow: Vec<Value> = cs.into_iter().map(mk).collect();
            let (rp, orig) = derive_rp(r)?;
            let chal = save_chal(d, "login", u, (&rp, &orig))?;
            let uv = if !hide_creds
                && u.is_some_and(|n| {
                    st.users
                        .iter()
                        .any(|x| x.username == n && x.totp_secret_b32.is_some())
                }) {
                "required"
            } else {
                "preferred"
            };
            let out = json!({"challenge": chal, "rpId": rp, "timeout": CHAL_TTL * 1000, "userVerification": uv, "allowCredentials": allow, "origin": orig});
            json_response(200, &out)
        }
        ("POST", "login/finish") => login_finish(d, st, r)?,
        ("GET", "credentials") => {
            let (u, _) = resolve_actor(st, r).ok_or_else(|| ej(401, "auth required"))?;
            let cs = list_creds(d, &u)?;
            json_response(200, &json!({"credentials": cs}))
        }
        ("DELETE", p) => {
            let Some(cid) = p.strip_prefix("credentials/") else {
                return Ok(None);
            };
            bail!(cid.is_empty() || cid.contains('/'), 400, "bad cred id");
            let (u, role) = delete_write_actor(st, r)?;
            let cred = load_cred(d, cid)?.ok_or_else(|| ej(404, "not found"))?;
            bail!(cred.1 != u && role != "admin", 403, "forbidden");
            let q = "DELETE FROM webauthn_credentials WHERE credential_id_b64=?1";
            tx(d, |t| {
                t.execute(q, params![cid])?;
                Ok(())
            })
            .map_err(|e| ej(500, e))?;
            record_audit(d, &u, "auth.webauthn.delete", cid);
            json_response(200, &json!({"ok": true, "deleted": cid}))
        }
        _ => return Ok(None),
    }))
}

/// Dispatch WebAuthn passkey HTTP API routes (`/api/v1/auth/webauthn/*`).
pub fn handle_webauthn_route(repo: &Repository, req: &HttpRequest) -> Option<HttpResponse> {
    let sub = req.path.strip_prefix("/api/v1/auth/webauthn/")?;
    let dir = repo.common_dir();
    let store = ForgeStore::load_shared(dir);
    if store.corrupt {
        return Some(corrupt_store_json_response());
    }
    dispatch(dir, &store, req, sub).unwrap_or_else(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::store::{PatRecord, UserAccount};
    use ed25519_dalek::{Signer as _, SigningKey};
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _};

    fn sl(o: &mut Vec<u8>, m: u8, b: &[u8]) {
        let (p, n) = (m << 5, b.len());
        if n < 24 {
            o.push(p | (n as u8));
        } else {
            o.extend_from_slice(&[p | 24, n as u8]);
        }
        o.extend_from_slice(b);
    }
    fn mk_att(rp: &str, cid: &[u8], sc: u32, cose: &[u8]) -> Vec<u8> {
        let mut ad = Sha256::digest(rp.as_bytes()).to_vec();
        ad.push(FLAG_UP | FLAG_AT);
        ad.extend_from_slice(&sc.to_be_bytes());
        ad.extend_from_slice(&[0x11u8; 16]);
        ad.extend_from_slice(&(cid.len() as u16).to_be_bytes());
        ad.extend_from_slice(cid);
        ad.extend_from_slice(cose);
        let mut att = vec![0xa2];
        let items: [(u8, &[u8]); 4] = [(3, b"fmt"), (3, b"none"), (3, b"authData"), (2, &ad)];
        for (m, b) in items {
            sl(&mut att, m, b);
        }
        att
    }
    fn req(repo: &Repository, m: &str, p: &str, b: Value, ck: Option<&str>) -> HttpResponse {
        let mut r = HttpRequest::new(m, p, "", b.to_string().into_bytes());
        r.host = Some("127.0.0.1:8080".into());
        r.cookie = ck.map(String::from);
        handle_webauthn_route(repo, &r).unwrap()
    }
    fn jv(r: &HttpResponse) -> Value {
        serde_json::from_slice(&r.body).unwrap()
    }
    fn sha256_hex_t(s: &str) -> String {
        Sha256::digest(s.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn webauthn_es256_ed25519_lifecycle_anti_clone_and_cbor_fuzz() {
        let dir = tempfile::TempDir::new().unwrap();
        for p in ["objects", "refs/heads"] {
            std::fs::create_dir_all(dir.path().join(p)).unwrap();
        }
        std::fs::write(dir.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let (tok, csrf) = (generate_token("arks_sess_"), generate_token("csrf_"));
        let rw_pat = "arks_pat_rw_test_token";
        let now = now_unix();
        ForgeStore::update(dir.path(), |s| {
            s.users.push(UserAccount {
                username: "alice".into(),
                password_hash: String::new(),
                role: "admin".into(),
                ssh_keys: vec![],
                created_at: now,
                totp_secret_b32: None,
                recovery_codes: vec![],
                external_ids: vec![],
            });
            s.sessions.push(SessionRecord {
                token: hash_session_token(&tok),
                username: "alice".into(),
                csrf_token: csrf.clone(),
                expires_at: now + SESSION_ABS_SECS,
                last_seen_at: now,
            });
            s.pats.push(PatRecord {
                id: 1,
                username: "alice".into(),
                name: "rw".into(),
                token_hash: sha256_hex_t(rw_pat),
                prefix: "arks_pat_rw".into(),
                created_at: now,
                scopes: vec!["repo:write".into()],
                expires_at: None,
                last_used_at: None,
            });
        })
        .unwrap();
        let repo = Repository::open(dir.path()).unwrap();
        let (orig, rp) = ("http://127.0.0.1:8080", "127.0.0.1");
        let (ck, pfx) = (format!("arks_session={tok}"), "/api/v1/auth/webauthn");
        let (rbp, rfp) = (
            format!("{pfx}/register/begin"),
            format!("{pfx}/register/finish"),
        );
        let cp = format!("{pfx}/credentials");

        // P1-5: Read-only GET must not create enterprise_id.db.
        let db_path = active_forge_dir(repo.common_dir()).join("enterprise_id.db");
        assert_eq!(req(&repo, "GET", &cp, json!({}), Some(&ck)).status, 200);
        assert!(!db_path.exists());

        // P0-3: PAT rejected on register/begin (403) even for admin user.
        let mut pat_req = HttpRequest::new("POST", &rbp, "", b"{}".to_vec());
        pat_req.host = Some("127.0.0.1:8080".into());
        pat_req.authorization = Some(format!("Bearer {rw_pat}"));
        assert_eq!(handle_webauthn_route(&repo, &pat_req).unwrap().status, 403);

        // P0-2: Spoofed/missing/invalid Host fails closed (400), and env binding ignores Host.
        for bad_host in [
            None,
            Some(""),
            Some("userinfo@localhost"),
            Some("127.0.0.1/evil"),
            Some("127.0.0.1?q=1"),
            Some("127.0.0.1#f"),
            Some("127.0.0.1\\evil"),
            Some("127.0.0.1:notaport"),
        ] {
            let mut br = HttpRequest::new(
                "POST",
                &rbp,
                "",
                json!({"_csrf": csrf}).to_string().into_bytes(),
            );
            br.host = bad_host.map(String::from);
            br.cookie = Some(ck.clone());
            assert_eq!(handle_webauthn_route(&repo, &br).unwrap().status, 400);
        }
        let mut spoof = HttpRequest::new("POST", &rbp, "", vec![]);
        spoof.host = Some("evil.local:9999".into());
        let bound = derive_rp_with(
            &spoof,
            Some("arks.local"),
            Some("https://auth.arks.local:8443"),
            None,
        )
        .unwrap();
        assert_eq!(
            bound,
            ("arks.local".into(), "https://auth.arks.local:8443".into())
        );

        let rb = req(&repo, "POST", &rbp, json!({"_csrf": csrf}), Some(&ck));
        let chal = jv(&rb)["challenge"].as_str().unwrap().to_string();

        let rng = SystemRandom::new();
        let p8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let kp =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, p8.as_ref(), &rng).unwrap();
        let pk = kp.public_key().as_ref();
        let mut cose = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21];
        sl(&mut cose, 2, &pk[1..33]);
        cose.push(0x22);
        sl(&mut cose, 2, &pk[33..65]);
        let (cid, att) = (b64url(b"es256-1"), mk_att(rp, b"es256-1", 1, &cose));
        let cdj = json!({"type": "webauthn.create", "challenge": chal, "origin": orig}).to_string();
        let rf = json!({"_csrf": csrf, "label": "k1", "clientDataJSON": b64url(cdj.as_bytes()), "attestationObject": b64url(&att)});
        let s1 = req(&repo, "POST", &rfp, rf.clone(), Some(&ck)).status;
        let s2 = req(&repo, "POST", &rfp, rf, Some(&ck)).status;
        assert_eq!((s1, s2), (201, 401));

        let (lbp, lfp) = (format!("{pfx}/login/begin"), format!("{pfx}/login/finish"));
        let mk_ad_f = |rp_s: &str, flags: u8, sc: u32| {
            let mut ad = Sha256::digest(rp_s.as_bytes()).to_vec();
            ad.push(flags);
            ad.extend_from_slice(&sc.to_be_bytes());
            ad
        };
        let mk_ad = |sc: u32| mk_ad_f(rp, FLAG_UP, sc);
        let mk_l_f = |sc: u32, flags: u8, tamper: bool, bad_o: bool| -> Value {
            let lb = req(&repo, "POST", &lbp, json!({"username": "alice"}), None);
            let ch = jv(&lb)["challenge"].as_str().unwrap().to_string();
            let o = if bad_o { "https://evil.local" } else { orig };
            let cdj = json!({"type": "webauthn.get", "challenge": ch, "origin": o}).to_string();
            let ad = mk_ad_f(rp, flags, sc);
            let mut msg = ad.clone();
            msg.extend_from_slice(&Sha256::digest(cdj.as_bytes()));
            let mut sig = kp.sign(&rng, &msg).unwrap().as_ref().to_vec();
            if tamper {
                sig[0] ^= 0xff;
            }
            json!({"credentialId": cid, "clientDataJSON": b64url(cdj.as_bytes()), "authenticatorData": b64url(&ad), "signature": b64url(&sig)})
        };
        let mk_l = |sc: u32, tamper: bool, bad_o: bool| mk_l_f(sc, FLAG_UP, tamper, bad_o);
        let b1 = mk_l(2, false, false);
        let r1 = req(&repo, "POST", &lfp, b1.clone(), None);
        assert!(r1.status == 200 && r1.extra_headers.iter().any(|(k, _)| k == "Set-Cookie"));
        let chk = |b: Value, code: u16| assert_eq!(req(&repo, "POST", &lfp, b, None).status, code);
        chk(b1, 401);
        chk(mk_l(5, false, false), 200);
        chk(mk_l(4, false, false), 401);
        chk(mk_l(6, true, false), 401);
        chk(mk_l(7, false, true), 401);

        // P0-2: rp_id mismatch rejected (401) when login/begin used a different Host RP ID.
        let mut lb_other = HttpRequest::new(
            "POST",
            &lbp,
            "",
            json!({"username": "alice"}).to_string().into_bytes(),
        );
        lb_other.host = Some("localhost:8080".into());
        let lb_other_r = handle_webauthn_route(&repo, &lb_other).unwrap();
        let ch_other = jv(&lb_other_r)["challenge"].as_str().unwrap().to_string();
        let cdj_o = json!({"type": "webauthn.get", "challenge": ch_other, "origin": "http://localhost:8080"}).to_string();
        let ad_o = mk_ad_f("localhost", FLAG_UP, 8);
        let mut msg_o = ad_o.clone();
        msg_o.extend_from_slice(&Sha256::digest(cdj_o.as_bytes()));
        let sig_o = kp.sign(&rng, &msg_o).unwrap();
        let mut lf_other = HttpRequest::new(
            "POST",
            &lfp,
            "",
            json!({"credentialId": cid, "clientDataJSON": b64url(cdj_o.as_bytes()), "authenticatorData": b64url(&ad_o), "signature": b64url(sig_o.as_ref())}).to_string().into_bytes(),
        );
        lf_other.host = Some("localhost:8080".into());
        assert_eq!(handle_webauthn_route(&repo, &lf_other).unwrap().status, 401);

        // P1-5: Private repo hides allowCredentials from unauthenticated login/begin.
        ForgeStore::update(dir.path(), |s| s.visibility = "private".into()).unwrap();
        let lb_priv = req(&repo, "POST", &lbp, json!({"username": "alice"}), None);
        assert!(
            jv(&lb_priv)["allowCredentials"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        ForgeStore::update(dir.path(), |s| s.visibility = "public".into()).unwrap();

        // P1-5: 2FA-protected account requires FLAG_UV (0x04) on login/finish.
        ForgeStore::update(dir.path(), |s| {
            s.users[0].totp_secret_b32 = Some("JBSWY3DPEHPK3PXP".into());
        })
        .unwrap();
        chk(mk_l_f(9, FLAG_UP, false, false), 401);
        chk(mk_l_f(10, FLAG_UP | FLAG_UV, false, false), 200);

        // P0-3: Non-admin-scoped PAT rejected on DELETE credentials/{cid} (403).
        let dp = format!("{pfx}/credentials/{cid}");
        let mut del_pat = HttpRequest::new("DELETE", &dp, "", b"{}".to_vec());
        del_pat.host = Some("127.0.0.1:8080".into());
        del_pat.authorization = Some(format!("Bearer {rw_pat}"));
        assert_eq!(handle_webauthn_route(&repo, &del_pat).unwrap().status, 403);

        let lr = req(&repo, "GET", &cp, json!({}), Some(&ck));
        let dr = req(&repo, "DELETE", &dp, json!({"_csrf": csrf}), Some(&ck));
        assert_eq!(jv(&lr)["credentials"].as_array().unwrap().len(), 1);
        assert_eq!(dr.status, 200);

        // P1-5: Rate limit triggers 429 after 10 failed login/finish attempts.
        let rl_cdj = b64url(
            br#"{"type":"webauthn.get","challenge":"c_rl","origin":"http://127.0.0.1:8080"}"#,
        );
        let rl_body = json!({"credentialId": "missing-rl-cred", "clientDataJSON": rl_cdj, "authenticatorData": b64url(&mk_ad(1)), "signature": b64url(b"sig")}).to_string().into_bytes();
        for i in 0..11 {
            let mut r = HttpRequest::new("POST", &lfp, "", rl_body.clone())
                .with_header("x-arks-client-ip", "198.51.100.77");
            r.host = Some("127.0.0.1:8080".into());
            let exp = if i < 10 { 401 } else { 429 };
            assert_eq!(handle_webauthn_route(&repo, &r).unwrap().status, exp);
        }

        let sk = SigningKey::from_bytes(&[42u8; 32]);
        let mut ec = vec![0xa4, 0x01, 0x01, 0x03, 0x27, 0x20, 0x06, 0x21];
        sl(&mut ec, 2, sk.verifying_key().as_bytes());
        let c1 = json!({"type": "webauthn.create", "challenge": "c1", "origin": orig}).to_string();
        let (e_att, e1) = (mk_att(rp, b"ed-1", 0, &ec), mk_exp("c1", rp, orig));
        let reg = verify_registration_response(c1.as_bytes(), &e_att, e1).unwrap();
        let c2 = json!({"type": "webauthn.get", "challenge": "c2", "origin": orig}).to_string();
        let ad = mk_ad(1);
        let mut msg = ad.clone();
        msg.extend_from_slice(&Sha256::digest(c2.as_bytes()));
        let sig = sk.sign(&msg).to_bytes();
        let st = mk_sk(COSE_EDDSA, &reg.public_key_bytes, 0);
        let (e2, eb) = (mk_exp("c2", rp, orig), mk_exp("c2", "bad.local", orig));
        let ok = verify_authentication_response(c2.as_bytes(), &ad, &sig, e2, st);
        let bad = verify_authentication_response(c2.as_bytes(), &ad, &sig, eb, st);
        assert!(ok.unwrap() == 1 && bad.is_err());
        let fz = |b: &[u8]| assert!(decode_cbor(b).is_err());
        fz(&[]);
        fz(&[0x18]);
        fz(&[0x58, 0xff, 1]);
        fz(&[0x62, 0xff, 0xfe]);
        fz(&[0x9b; 9]);
        fz(&[0x81; 24]);
        fz(&[1, 2]);
    }
}
