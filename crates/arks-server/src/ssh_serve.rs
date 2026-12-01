//! In-process SSH listener for `arks serve` (durable accept + live rebind).
//!
//! Evidence: B1/B2 OpenSSH ChaCha wire + `git clone ssh://`
//! ([[evidence:root/20261110235116-claimed-ssh]]) and B7 SSH dual-bind rebind
//! ([[evidence:root/20261111092000-claimed-rebind-ssh]]); with both, the IW-SSH-LABEL
//! drop condition holds and the listener carries no Partial readiness label (queue Q21).
//!
//! Max honest wire today (structured stages):
//! 1. resolve host-key + `authorized_keys` paths (env / options / defaults)
//! 2. prove TCP bind on the requested listen address
//! 3. optional RFC 4253 identification exchange
//! 4. optional SSH_MSG_KEXINIT exchange + peer name-list parse
//! 5. local curve25519-sha256 ECDH (+ peer ECDH INIT when offered)
//! 6. host-key **sign** Partial (OpenSSH ed25519 unencrypted) + NEWKEYS when key loads
//! 7. OpenSSH `chacha20-poly1305 (OpenSSH)` packet protection after NEWKEYS
//! 8. wire publickey auth verify against `authorized_keys` (Partial; when peer continues)
//! 9. session channel + `exec` → `git-upload-pack`|`git-receive-pack` dispatch into
//!    `upload_pack_stream` / `receive_pack_stream` (Partial; when channel opens)
//!
//! SoT §17(c)/(d): durable accept + same-process live rebind; bind failure stays
//! fail-closed and silent degrade is forbidden. Ops SSHD + `arks upload-pack` /
//! `receive-pack` remains valid. Cite: [[sot:root/arks-self-host-server]]

use crate::error::ServerError;
use crate::push_policy::Pusher;
use crate::serve::ListenRebindSlot;
use crate::ssh_openssh_chacha::OpenSshChaCha;
use crate::ssh_pq_crypto::{
    CIPHER_AES256_GCM_OPENSSH, KEX_MLKEM768X25519_SHA256, OpenSshAes256Gcm,
    compute_mlkem768x25519_exchange_hash, derive_ssh_key_sha256, encode_hybrid_k_string,
    is_supported_openssh_cert_type, parse_ecdsa_p256_public_blob, parse_sk_ecdsa_p256_public_blob,
    parse_sk_ed25519_public_blob, rekey_bytes_override, server_reply_mlkem768x25519,
    verify_openssh_user_cert, verify_ssh_user_key_signature,
};
use crate::stdio::{receive_pack_stream_as, upload_pack_stream, upload_pack_stream_with_protocol};
use crate::web_ui::store::ForgeStore;
use arks_repo::Repository;
use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::{Cursor, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use x25519_dalek::{PublicKey, StaticSecret};

/// RFC 4254 advertised local receive window (2 MiB).
const SSH_LOCAL_INITIAL_WINDOW: u32 = 2 * 1024 * 1024;
/// Replenish local receive window via `SSH_MSG_CHANNEL_WINDOW_ADJUST` once consumed >= 512 KiB.
const SSH_LOCAL_WINDOW_REFILL_THRESHOLD: u32 = 512 * 1024;
/// RFC 4254 advertised maximum packet size.
const SSH_LOCAL_MAX_PACKET: u32 = 32_768;
/// Maximum unread inbound channel bytes buffered in `SshChannelPipe.inbox` (4 MiB).
const SSH_CHANNEL_INBOX_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Lifetime in seconds for ephemeral `git-lfs-authenticate` Bearer tokens.
const SSH_LFS_TOKEN_TTL_SECS: u64 = 3600;
/// Default byte threshold for automatic RFC 4253 §9 SSH session rekeying (1 GiB).
const SSH_DEFAULT_REKEY_BYTES: u64 = 1024 * 1024 * 1024;
/// Minimum allowed byte threshold when overriding via `ARKS_SSH_REKEY_BYTES`.
const SSH_MIN_REKEY_BYTES: u64 = 4096;
/// Default elapsed-time threshold for automatic RFC 4253 §9 SSH session rekeying (1 hour).
const SSH_DEFAULT_REKEY_SECS: u64 = 3600;

fn ssh_rekey_bytes_limit() -> u64 {
    if let Some(ov) = rekey_bytes_override() {
        return ov.max(SSH_MIN_REKEY_BYTES);
    }
    if let Ok(raw) = std::env::var("ARKS_SSH_REKEY_BYTES") {
        if let Ok(val) = raw.trim().parse::<u64>() {
            if val > 0 {
                return val.max(SSH_MIN_REKEY_BYTES);
            }
        }
    }
    SSH_DEFAULT_REKEY_BYTES
}

/// Stop flag + join handle of a background listener thread.
type ListenerThread = thread::JoinHandle<Result<(), ServerError>>;

/// Named fail-closed stages for in-process SSH Partial (not Claimed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // IdExchange retained for stage vocabulary / future accept-path notes.
enum SshStage {
    IdExchange,
    KexInit,
    AlgoSelect,
    Ecdh,
    HostKeySign,
    NewKeys,
    EncryptedTransport,
    AuthPublickey,
    ChannelSession,
}

impl SshStage {
    fn as_str(self) -> &'static str {
        match self {
            Self::IdExchange => "id_exchange",
            Self::KexInit => "kexinit",
            Self::AlgoSelect => "algo_select",
            Self::Ecdh => "ecdh_curve25519",
            Self::HostKeySign => "host_key_sign",
            Self::NewKeys => "newkeys",
            Self::EncryptedTransport => "encrypted_transport",
            Self::AuthPublickey => "auth_publickey",
            Self::ChannelSession => "channel_session",
        }
    }
}

/// Options for the in-process SSH git listener.
#[derive(Debug, Clone)]
pub struct ServeSshOptions {
    pub listen: SocketAddr,
    /// Repository or base path the listener would serve.
    pub path: PathBuf,
    /// Host key path (OpenSSH-format expected when Claimed). Default / env override.
    pub host_key: PathBuf,
    /// `authorized_keys` path for public-key auth (when Claimed).
    pub authorized_keys: PathBuf,
    /// Optional same-process live rebind target (§17(c); B7 SSH dual-bind drain).
    pub rebind_desired: Option<ListenRebindSlot>,
}

impl ServeSshOptions {
    /// Build options with default key paths under `~/.config/arks/ssh/` (or env).
    pub fn with_defaults(listen: SocketAddr, path: PathBuf) -> Self {
        Self {
            listen,
            path,
            host_key: default_host_key_path(),
            authorized_keys: default_authorized_keys_path(),
            rebind_desired: None,
        }
    }
}

/// Default host key: `ARKS_SERVE_SSH_HOST_KEY` or `~/.config/arks/ssh/host_key`.
pub fn default_host_key_path() -> PathBuf {
    if let Ok(p) = std::env::var("ARKS_SERVE_SSH_HOST_KEY") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    arks_config_dir().join("ssh").join("host_key")
}

/// Default authorized_keys: `ARKS_SERVE_SSH_AUTHORIZED_KEYS` or
/// `~/.config/arks/ssh/authorized_keys`.
pub fn default_authorized_keys_path() -> PathBuf {
    if let Ok(p) = std::env::var("ARKS_SERVE_SSH_AUTHORIZED_KEYS") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    arks_config_dir().join("ssh").join("authorized_keys")
}

fn arks_config_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("arks")
}

fn path_status(p: &Path) -> &'static str {
    if p.is_file() {
        "present"
    } else if p.exists() {
        "exists-not-file"
    } else {
        "missing"
    }
}

/// Probe host-key bytes for known OpenSSH / PEM markers (auth scaffolding; no load Claimed).
fn probe_host_key_format(path: &Path) -> String {
    if !path.is_file() {
        return "absent".into();
    }
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return format!("unreadable ({e})"),
    };
    let mut buf = [0u8; 96];
    let n = f.read(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]);
    if head.starts_with("openssh-key-v1") || head.contains("BEGIN OPENSSH PRIVATE KEY") {
        "openssh-private-key-marker".into()
    } else if head.contains("BEGIN RSA PRIVATE KEY")
        || head.contains("BEGIN EC PRIVATE KEY")
        || head.contains("BEGIN PRIVATE KEY")
    {
        "pem-private-key-marker".into()
    } else if head.starts_with("ssh-") || head.starts_with("ecdsa-") || head.starts_with("sk-") {
        "public-key-line-like".into()
    } else if n == 0 {
        "empty-file".into()
    } else {
        "unknown-bytes".into()
    }
}

/// Count non-empty, non-comment lines in authorized_keys (auth scaffolding; no verify Claimed).
fn probe_authorized_keys(path: &Path) -> String {
    if !path.is_file() {
        return "absent".into();
    }
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => return format!("unreadable ({e})"),
    };
    let mut ed25519 = 0usize;
    let mut rsa = 0usize;
    let mut ecdsa = 0usize;
    let mut total = 0usize;
    for line in raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        total += 1;
        let algo = line.split_whitespace().next().unwrap_or("");
        if algo.contains("ed25519") {
            ed25519 += 1;
        } else if algo.starts_with("ssh-rsa") || algo.starts_with("rsa-sha2-") {
            rsa += 1;
        } else if algo.starts_with("ecdsa-sha2-") {
            ecdsa += 1;
        }
    }
    if rsa > 0 || ecdsa > 0 {
        format!(
            "lines={total} (ed25519={ed25519}, rsa={rsa}, ecdsa={ecdsa}; note: in-process SSH authenticates ed25519 keys)"
        )
    } else {
        format!("lines={total} (ed25519={ed25519})")
    }
}

fn ssh_string(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

fn ssh_name_list(names: &[&str]) -> Vec<u8> {
    let joined = names.join(",");
    ssh_string(joined.as_bytes())
}

fn read_ssh_name_list(buf: &[u8], off: &mut usize) -> Option<Vec<String>> {
    if *off + 4 > buf.len() {
        return None;
    }
    let len = u32::from_be_bytes(buf[*off..*off + 4].try_into().ok()?) as usize;
    *off += 4;
    if *off + len > buf.len() {
        return None;
    }
    let s = std::str::from_utf8(&buf[*off..*off + len]).ok()?;
    *off += len;
    if s.is_empty() {
        return Some(Vec::new());
    }
    Some(s.split(',').map(|x| x.to_string()).collect())
}

fn read_ssh_bytes(buf: &[u8], off: &mut usize) -> Option<Vec<u8>> {
    if *off + 4 > buf.len() {
        return None;
    }
    let len = u32::from_be_bytes(buf[*off..*off + 4].try_into().ok()?) as usize;
    *off += 4;
    if *off + len > buf.len() {
        return None;
    }
    let out = buf[*off..*off + len].to_vec();
    *off += len;
    Some(out)
}

/// Host-key material for Partial sign (OpenSSH ed25519 unencrypted only).
#[derive(Clone)]
struct HostEd25519 {
    signing: SigningKey,
    /// SSH wire blob: string("ssh-ed25519") || string(32-byte pub).
    public_blob: Vec<u8>,
}

fn load_host_ed25519(path: &Path) -> Result<HostEd25519, String> {
    if !path.is_file() {
        return Err("host_key absent".into());
    }
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&raw);
    let b64: String = if text.contains("BEGIN OPENSSH PRIVATE KEY") {
        text.lines()
            .filter(|l| !l.starts_with("-----") && !l.trim().is_empty())
            .collect::<String>()
    } else if raw.starts_with(b"openssh-key-v1\0") {
        return parse_openssh_ed25519_bin(&raw);
    } else {
        return Err("not OpenSSH PEM / openssh-key-v1".into());
    };
    let bin = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.trim())
        .map_err(|e| format!("base64: {e}"))?;
    parse_openssh_ed25519_bin(&bin)
}

fn parse_openssh_ed25519_bin(bin: &[u8]) -> Result<HostEd25519, String> {
    const MAGIC: &[u8] = b"openssh-key-v1\0";
    if !bin.starts_with(MAGIC) {
        return Err("missing openssh-key-v1 magic".into());
    }
    let mut off = MAGIC.len();
    let cipher = read_ssh_bytes(bin, &mut off).ok_or("ciphername")?;
    let kdf = read_ssh_bytes(bin, &mut off).ok_or("kdfname")?;
    let _kdfopts = read_ssh_bytes(bin, &mut off).ok_or("kdfoptions")?;
    if cipher.as_slice() != b"none" || kdf.as_slice() != b"none" {
        return Err("encrypted OpenSSH host key not Partial-wired (none/none only)".into());
    }
    let nkeys = read_u32(bin, &mut off)?;
    if nkeys != 1 {
        return Err(format!("num_keys={nkeys} (Partial expects 1)"));
    }
    let pub_blob = read_ssh_bytes(bin, &mut off).ok_or("public key blob")?;
    let priv_block = read_ssh_bytes(bin, &mut off).ok_or("private block")?;
    let mut poff = 0usize;
    let _c1 = read_u32(&priv_block, &mut poff)?;
    let _c2 = read_u32(&priv_block, &mut poff)?;
    let keytype = read_ssh_bytes(&priv_block, &mut poff).ok_or("keytype")?;
    if keytype.as_slice() != b"ssh-ed25519" {
        return Err(format!(
            "host key type {} (Partial ed25519 only)",
            String::from_utf8_lossy(&keytype)
        ));
    }
    let _pub_in_priv = read_ssh_bytes(&priv_block, &mut poff).ok_or("pubkey in priv")?;
    let secret = read_ssh_bytes(&priv_block, &mut poff).ok_or("secret")?;
    // OpenSSH stores 64-byte ed25519 private as seed(32)||public(32).
    if secret.len() < 32 {
        return Err(format!("ed25519 secret len {}", secret.len()));
    }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&secret[..32]);
    let signing = SigningKey::from_bytes(&seed);
    // Prefer the public blob from the file header (SSH wire).
    let public_blob = if pub_blob.starts_with(&[0, 0, 0, 11]) || pub_blob.len() > 4 {
        pub_blob
    } else {
        build_ssh_ed25519_public_blob(signing.verifying_key().as_bytes())
    };
    Ok(HostEd25519 {
        signing,
        public_blob,
    })
}

fn read_u32(buf: &[u8], off: &mut usize) -> Result<u32, String> {
    if *off + 4 > buf.len() {
        return Err("u32 short".into());
    }
    let bytes: [u8; 4] = buf[*off..*off + 4]
        .try_into()
        .map_err(|_| "u32 slice mismatch".to_string())?;
    let v = u32::from_be_bytes(bytes);
    *off += 4;
    Ok(v)
}

fn build_ssh_ed25519_public_blob(pub32: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(ssh_string(b"ssh-ed25519"));
    out.extend(ssh_string(pub32));
    out
}

fn sign_ssh_ed25519(host: &HostEd25519, data: &[u8]) -> Vec<u8> {
    let sig = host.signing.sign(data);
    let mut out = Vec::new();
    out.extend(ssh_string(b"ssh-ed25519"));
    out.extend(ssh_string(&sig.to_bytes()));
    out
}

/// RFC 4253 SSH_MSG_KEXINIT — advertise post-quantum `mlkem768x25519-sha256` +
/// `curve25519-sha256` and AEAD ciphers (`chacha20-poly1305 (OpenSSH)`,
/// `aes256-gcm (OpenSSH)`).
fn build_kexinit_payload(advertise_ed25519: bool, include_strict_kex: bool) -> Vec<u8> {
    let mut p = Vec::with_capacity(320);
    p.push(20); // SSH_MSG_KEXINIT
    let cookie = StaticSecret::random().to_bytes();
    p.extend_from_slice(&cookie[..16]);
    if include_strict_kex {
        p.extend(ssh_name_list(&[
            KEX_MLKEM768X25519_SHA256,
            "curve25519-sha256",
            crate::ssh_pq_crypto::KEX_CURVE25519_LIBSSH,
            crate::ssh_pq_crypto::KEX_STRICT_SERVER_OPENSSH,
        ]));
    } else {
        p.extend(ssh_name_list(&[
            KEX_MLKEM768X25519_SHA256,
            "curve25519-sha256",
            crate::ssh_pq_crypto::KEX_CURVE25519_LIBSSH,
        ]));
    }
    if advertise_ed25519 {
        p.extend(ssh_name_list(&["ssh-ed25519"]));
    } else {
        // Honest Missing hostkey name when key unloadable.
        p.extend(ssh_name_list(&["arks-partial-missing-hostkey-sign"]));
    }
    // Advertise supported AEAD ciphers. MAC is implicit for both AEAD ciphers.
    p.extend(ssh_name_list(&[
        crate::ssh_pq_crypto::CIPHER_CHACHA20_POLY1305_OPENSSH,
        CIPHER_AES256_GCM_OPENSSH,
    ]));
    p.extend(ssh_name_list(&[
        crate::ssh_pq_crypto::CIPHER_CHACHA20_POLY1305_OPENSSH,
        CIPHER_AES256_GCM_OPENSSH,
    ]));
    p.extend(ssh_name_list(&["hmac-sha2-256", "hmac-sha2-512"]));
    p.extend(ssh_name_list(&["hmac-sha2-256", "hmac-sha2-512"]));
    p.extend(ssh_name_list(&["none"]));
    p.extend(ssh_name_list(&["none"]));
    p.extend(ssh_name_list(&[]));
    p.extend(ssh_name_list(&[]));
    p.push(0); // first_kex_packet_follows = false
    p.extend_from_slice(&0u32.to_be_bytes());
    p
}

/// Write one unencrypted SSH binary packet (no MAC — pre-NEWKEYS / cleartext Partial).
fn write_ssh_packet(stream: &mut TcpStream, payload: &[u8]) -> std::io::Result<()> {
    let mut padding_len = 4usize;
    while (4 + 1 + payload.len() + padding_len) % 8 != 0 {
        padding_len += 1;
    }
    let packet_length = (1 + payload.len() + padding_len) as u32;
    stream.write_all(&packet_length.to_be_bytes())?;
    stream.write_all(&[padding_len as u8])?;
    stream.write_all(payload)?;
    stream.write_all(&vec![0u8; padding_len])?;
    Ok(())
}

fn read_ssh_packet(stream: &mut TcpStream, max_payload: usize) -> std::io::Result<Vec<u8>> {
    let mut lenbuf = [0u8; 4];
    stream.read_exact(&mut lenbuf)?;
    let packet_length = u32::from_be_bytes(lenbuf) as usize;
    if packet_length < 5 || packet_length > max_payload + 256 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("ssh packet_length out of range ({packet_length})"),
        ));
    }
    let mut rest = vec![0u8; packet_length];
    stream.read_exact(&mut rest)?;
    let padding_len = rest[0] as usize;
    if padding_len + 1 > rest.len() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "ssh padding_length invalid",
        ));
    }
    let payload_end = rest.len() - padding_len;
    Ok(rest[1..payload_end].to_vec())
}

/// Read identification lines without reading past LF into the first binary
/// packet. RFC 4253 permits pre-identification banner lines.
fn read_ssh_identification(stream: &mut TcpStream) -> std::io::Result<String> {
    for _ in 0..50 {
        let mut line = Vec::with_capacity(64);
        loop {
            let mut byte = [0u8; 1];
            stream.read_exact(&mut byte)?;
            line.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
            if line.len() >= 255 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "SSH identification line exceeds 255 bytes",
                ));
            }
        }
        let line = String::from_utf8_lossy(&line)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        if line.starts_with("SSH-") {
            return Ok(line);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "SSH identification not found",
    ))
}

/// Local curve25519 ECDH self-check (Partial crypto evidence; not peer handshake Claimed).
fn curve25519_ecdh_selfcheck() -> Result<String, String> {
    let a_secret = StaticSecret::random();
    let a_public = PublicKey::from(&a_secret);
    let b_secret = StaticSecret::random();
    let b_public = PublicKey::from(&b_secret);
    let shared_a = a_secret.diffie_hellman(&b_public);
    let shared_b = b_secret.diffie_hellman(&a_public);
    if shared_a.as_bytes() != shared_b.as_bytes() {
        return Err("shared secret mismatch".into());
    }
    let mut h = Sha256::new();
    h.update(b"arks-ssh-partial-ecdh");
    h.update(shared_a.as_bytes());
    let digest = h.finalize();
    Ok(format!(
        "ecdh_selfcheck=ok shared_sha256={:02x}{:02x}…",
        digest[0], digest[1]
    ))
}

/// One authorized SSH user public key entry parsed from `authorized_keys`.
struct AuthorizedUserKey {
    key_type: String,
    blob: Vec<u8>,
    /// Username extracted from an immediately preceding `# <user> (<title>)` comment line, if any.
    comment_user: Option<String>,
    no_touch_required: bool,
    verify_required: bool,
}

/// Authorized user keys and trusted CA public key blobs parsed from `authorized_keys`
/// and optional `ARKS_SERVE_SSH_TRUSTED_USER_CA_KEYS`.
struct AuthorizedKeysData {
    user_keys: Vec<AuthorizedUserKey>,
    trusted_ca_blobs: Vec<Vec<u8>>,
}

/// Authenticated SSH identity captured from `SSH_MSG_USERAUTH_REQUEST` + verified key/cert.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SshAuthIdentity {
    /// Raw username sent in `SSH_MSG_USERAUTH_REQUEST`.
    request_user: String,
    /// Username extracted from `# <user> (<title>)` in `authorized_keys`, or CA-verified principal.
    key_comment_user: Option<String>,
    /// Verified SSH wire public key blob (or inner key blob for certificates).
    public_blob: Vec<u8>,
}

/// Extract `<user>` from a `sync_authorized_keys` comment line of the form `# <user> (<title>)`.
fn parse_authorized_keys_comment_user(comment_line: &str) -> Option<String> {
    let rest = comment_line.trim().strip_prefix('#')?.trim();
    let (user_part, title_part) = rest.split_once('(')?;
    if !title_part.ends_with(')') {
        return None;
    }
    let user = user_part.trim();
    if user.is_empty()
        || user.len() > 80
        || user.starts_with('.')
        || !user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    Some(user.to_string())
}

fn is_supported_user_key_type(alg: &str) -> bool {
    matches!(
        alg,
        "ssh-ed25519"
            | crate::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH
            | "ecdsa-sha2-nistp256"
            | crate::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH
    )
}

fn is_supported_ca_key_type(alg: &str) -> bool {
    matches!(alg, "ssh-ed25519" | "ecdsa-sha2-nistp256")
}

fn validate_user_key_blob(alg: &str, blob: &[u8]) -> bool {
    match alg {
        "ssh-ed25519" => parse_ssh_ed25519_verifying(blob).is_some(),
        crate::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH => parse_sk_ed25519_public_blob(blob).is_ok(),
        "ecdsa-sha2-nistp256" => parse_ecdsa_p256_public_blob(blob).is_ok(),
        crate::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH => {
            parse_sk_ecdsa_p256_public_blob(blob).is_ok()
        }
        _ => false,
    }
}

/// Split an `authorized_keys` line into `(optional_options, key_type, base64_blob)` respecting
/// quoted option values (e.g., `command="..."`).
fn split_authorized_key_tokens(line: &str) -> Option<(Option<&str>, &str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    // Check if the first whitespace-delimited token is already a key type.
    let mut simple = trimmed.split_whitespace();
    let first = simple.next()?;
    if is_supported_user_key_type(first) {
        let b64 = simple.next()?;
        return Some((None, first, b64));
    }
    // Scan past options field, skipping whitespace inside double quotes.
    let bytes = trimmed.as_bytes();
    let mut idx = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    while idx < bytes.len() {
        let b = bytes[idx];
        if escaped {
            escaped = false;
        } else if b == b'\\' && in_quotes {
            escaped = true;
        } else if b == b'"' {
            in_quotes = !in_quotes;
        } else if b.is_ascii_whitespace() && !in_quotes {
            break;
        }
        idx += 1;
    }
    if idx >= bytes.len() {
        return None;
    }
    let opts = &trimmed[..idx];
    let rest = trimmed[idx..].trim_start();
    let mut rest_parts = rest.split_whitespace();
    let alg = rest_parts.next()?;
    let b64 = rest_parts.next()?;
    if !is_supported_user_key_type(alg) {
        return None;
    }
    Some((Some(opts), alg, b64))
}

fn options_contain_flag(opts: &str, flag: &str) -> bool {
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut tokens = Vec::new();
    for ch in opts.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' && in_quotes {
            escaped = true;
        } else if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == ',' && !in_quotes {
            tokens.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        tokens.push(cur.trim().to_string());
    }
    tokens.iter().any(|t| t == flag)
}

/// Parse one OpenSSH public key line (Ed25519, FIDO2 `sk-*`, or ECDSA P-256) into
/// `(key_type, wire_blob)`.
fn parse_authorized_user_key_line(line: &str) -> Option<(String, Vec<u8>)> {
    let (_opts, alg, b64) = split_authorized_key_tokens(line)?;
    let blob = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64).ok()?;
    if !validate_user_key_blob(alg, &blob) {
        return None;
    }
    Some((alg.to_string(), blob))
}

/// Parse a CA public key line (`@cert-authority [pattern] <alg> <b64>` or `<alg> <b64>`).
fn parse_ca_key_line(line: &str) -> Option<Vec<u8>> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }
    let (alg, b64) = if parts[0] == "@cert-authority" {
        if parts.len() >= 3 && is_supported_ca_key_type(parts[1]) {
            (parts[1], parts[2])
        } else if parts.len() >= 4 && is_supported_ca_key_type(parts[2]) {
            (parts[2], parts[3])
        } else {
            return None;
        }
    } else if parts.len() >= 2 && is_supported_ca_key_type(parts[0]) {
        (parts[0], parts[1])
    } else if let Some((Some(opts), alg, b64)) = split_authorized_key_tokens(trimmed) {
        if options_contain_flag(opts, "cert-authority") && is_supported_ca_key_type(alg) {
            (alg, b64)
        } else {
            return None;
        }
    } else {
        return None;
    };
    let blob = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64).ok()?;
    if !validate_user_key_blob(alg, &blob) {
        return None;
    }
    Some(blob)
}

/// Load trusted CA public key blobs from a file path or inline newline-separated key lines.
fn load_trusted_ca_keys_from_spec(spec: &str, out: &mut Vec<Vec<u8>>) {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return;
    }
    let path = Path::new(trimmed);
    if path.is_file() {
        if let Ok(raw) = std::fs::read_to_string(path) {
            for line in raw.lines() {
                if let Some(blob) = parse_ca_key_line(line) {
                    if !out.contains(&blob) {
                        out.push(blob);
                    }
                }
            }
        }
        return;
    }
    for line in trimmed.lines() {
        if let Some(blob) = parse_ca_key_line(line) {
            if !out.contains(&blob) {
                out.push(blob);
            }
        }
    }
}

/// Load authorized user keys (Ed25519, FIDO2 `sk-*`, ECDSA P-256) and trusted User CA keys
/// from `authorized_keys` (including `@cert-authority` / `cert-authority` lines) and
/// `ARKS_SERVE_SSH_TRUSTED_USER_CA_KEYS`, capturing `# <user> (<title>)` ownership comments.
fn load_authorized_keys_data(authorized_keys: &Path) -> AuthorizedKeysData {
    let mut data = AuthorizedKeysData {
        user_keys: Vec::new(),
        trusted_ca_blobs: Vec::new(),
    };
    if let Ok(raw) = std::fs::read_to_string(authorized_keys) {
        let mut pending_comment_user: Option<String> = None;
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() {
                pending_comment_user = None;
                continue;
            }
            if line.starts_with('#') {
                pending_comment_user = parse_authorized_keys_comment_user(line);
                continue;
            }
            let comment_user = pending_comment_user.take();
            if line.starts_with("@cert-authority") {
                if let Some(ca_blob) = parse_ca_key_line(line) {
                    if !data.trusted_ca_blobs.contains(&ca_blob) {
                        data.trusted_ca_blobs.push(ca_blob);
                    }
                }
                continue;
            }
            if let Some((opts, alg, b64)) = split_authorized_key_tokens(line) {
                let is_ca = opts
                    .map(|o| options_contain_flag(o, "cert-authority"))
                    .unwrap_or(false);
                if let Ok(blob) =
                    base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64)
                {
                    if is_ca {
                        if is_supported_ca_key_type(alg)
                            && validate_user_key_blob(alg, &blob)
                            && !data.trusted_ca_blobs.contains(&blob)
                        {
                            data.trusted_ca_blobs.push(blob);
                        }
                        continue;
                    }
                    if validate_user_key_blob(alg, &blob) {
                        let no_touch_required = opts
                            .map(|o| options_contain_flag(o, "no-touch-required"))
                            .unwrap_or(false);
                        let verify_required = opts
                            .map(|o| options_contain_flag(o, "verify-required"))
                            .unwrap_or(false);
                        data.user_keys.push(AuthorizedUserKey {
                            key_type: alg.to_string(),
                            blob,
                            comment_user,
                            no_touch_required,
                            verify_required,
                        });
                    }
                }
            }
        }
    }
    if let Ok(ca_spec) = std::env::var("ARKS_SERVE_SSH_TRUSTED_USER_CA_KEYS") {
        load_trusted_ca_keys_from_spec(&ca_spec, &mut data.trusted_ca_blobs);
    }
    data
}

/// Verify a non-certificate publickey signature against `authorized_keys`
/// (supports `ssh-ed25519`, `sk-ssh-ed25519 (OpenSSH)`, `ecdsa-sha2-nistp256`,
/// `sk-ecdsa-sha2-nistp256 (OpenSSH)`). Returns `Ok(comment_user)` on success.
fn verify_publickey_against_authorized(
    authorized_keys: &Path,
    public_blob: &[u8],
    challenge: &[u8],
    signature_blob: &[u8],
) -> Result<Option<String>, String> {
    let data = load_authorized_keys_data(authorized_keys);
    if data.user_keys.is_empty() {
        return Err("authorized_keys has no supported public key lines".into());
    }
    let presented_vk = parse_ssh_ed25519_verifying(public_blob);
    let Some(matched) = data.user_keys.iter().find(|entry| {
        entry.blob.as_slice() == public_blob
            || presented_vk.as_ref().is_some_and(|vk| {
                parse_ssh_ed25519_verifying(&entry.blob)
                    .is_some_and(|stored| stored.as_bytes() == vk.as_bytes())
            })
    }) else {
        return Err("public key not in authorized_keys".into());
    };
    verify_ssh_user_key_signature(
        public_blob,
        challenge,
        signature_blob,
        !matched.no_touch_required,
        matched.verify_required,
    )?;
    Ok(matched.comment_user.clone())
}

/// Check a `publickey` query (`has_sig == false`) against `authorized_keys` and trusted user CAs.
fn is_publickey_or_cert_authorized(
    authorized_keys: &Path,
    alg: &str,
    pubkey_blob: &[u8],
    request_user: &str,
) -> bool {
    let data = load_authorized_keys_data(authorized_keys);
    if is_supported_openssh_cert_type(alg) {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        return verify_openssh_user_cert(
            pubkey_blob,
            &data.trusted_ca_blobs,
            request_user,
            now_unix,
        )
        .is_ok_and(|cert| cert.cert_type_name == alg);
    }
    if !is_supported_user_key_type(alg) {
        return false;
    }
    data.user_keys.iter().any(|entry| {
        entry.key_type == alg
            && entry.blob.as_slice() == pubkey_blob
            && (!entry.verify_required
                || matches!(
                    entry.key_type.as_str(),
                    crate::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH
                        | crate::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH
                ))
    })
}

/// Verify a signed `publickey` auth request (direct key OR OpenSSH v01 user certificate).
/// Returns `(comment_or_cert_user, effective_inner_pubkey_blob)` on success.
fn verify_userauth_publickey_or_cert(
    authorized_keys: &Path,
    alg: &str,
    pubkey_blob: &[u8],
    request_user: &str,
    challenge: &[u8],
    signature_blob: &[u8],
) -> Result<(Option<String>, Vec<u8>), String> {
    let data = load_authorized_keys_data(authorized_keys);
    if is_supported_openssh_cert_type(alg) {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let cert =
            verify_openssh_user_cert(pubkey_blob, &data.trusted_ca_blobs, request_user, now_unix)?;
        if cert.cert_type_name != alg {
            return Err(format!(
                "cert algorithm mismatch: header={alg}, blob={}",
                cert.cert_type_name
            ));
        }
        verify_ssh_user_key_signature(
            &cert.inner_key_blob,
            challenge,
            signature_blob,
            !cert.no_touch_required,
            cert.require_user_verification,
        )?;
        // Only bind the principal as an attested identity when the CA explicitly named
        // valid_principals (wildcard certs with empty principals stay subject to single-user rules).
        let attested_user = if cert.valid_principals.is_empty() {
            None
        } else {
            Some(request_user.to_string())
        };
        return Ok((attested_user, cert.inner_key_blob));
    }

    if !is_supported_user_key_type(alg) {
        return Err(format!("unsupported publickey algorithm: {alg}"));
    }
    let presented_vk = parse_ssh_ed25519_verifying(pubkey_blob);
    let Some(matched) = data.user_keys.iter().find(|entry| {
        entry.key_type == alg
            && (entry.blob.as_slice() == pubkey_blob
                || presented_vk.as_ref().is_some_and(|vk| {
                    parse_ssh_ed25519_verifying(&entry.blob)
                        .is_some_and(|stored| stored.as_bytes() == vk.as_bytes())
                }))
    }) else {
        return Err("public key not in authorized_keys".into());
    };
    verify_ssh_user_key_signature(
        pubkey_blob,
        challenge,
        signature_blob,
        !matched.no_touch_required,
        matched.verify_required,
    )?;
    Ok((matched.comment_user.clone(), pubkey_blob.to_vec()))
}

/// Resolve the effective authenticated username for an SSH session against `ForgeStore` (`SEC-02`).
///
/// Trust precedence prevents login-name spoofing:
/// 1. Cryptographic match of the verified key against `store.users[*].ssh_keys`.
/// 2. Key-matched `# <user> (<title>)` annotation from `authorized_keys` (or CA-attested
///    principal), cross-checked against `store.users` when users are configured.
/// 3. `SSH_MSG_USERAUTH_REQUEST` username ONLY in single-user mode (`store.users.is_empty()`);
///    when `ForgeStore` users exist, never fall back to an untrusted `request_user` even for
///    keyless accounts.
fn resolve_ssh_identity(store: &ForgeStore, auth: &SshAuthIdentity) -> Option<String> {
    if store.corrupt {
        return None;
    }
    let presented_vk = parse_ssh_ed25519_verifying(&auth.public_blob);

    // 1. Direct cryptographic key match inside ForgeStore user records.
    if !auth.public_blob.is_empty() {
        for acct in &store.users {
            for rec in &acct.ssh_keys {
                if let Some((_alg, stored_blob)) =
                    parse_authorized_user_key_line(rec.public_key.trim())
                {
                    if stored_blob.as_slice() == auth.public_blob.as_slice() {
                        return Some(acct.username.clone());
                    }
                    if let (Some(vk), Some(stored_vk)) = (
                        presented_vk.as_ref(),
                        parse_ssh_ed25519_verifying(&stored_blob),
                    ) {
                        if stored_vk.as_bytes() == vk.as_bytes() {
                            return Some(acct.username.clone());
                        }
                    }
                }
            }
        }
    }

    // 2. `# <user> (<title>)` ownership annotation from `authorized_keys` or CA principal.
    if let Some(ref comment_user) = auth.key_comment_user {
        let cu = comment_user.trim();
        if !cu.is_empty() {
            if store.users.is_empty() {
                return Some(cu.to_string());
            }
            if let Some(acct) = store.users.iter().find(|u| u.username == cu) {
                return Some(acct.username.clone());
            }
            // Key explicitly belongs to an unknown user; never fall back to request_user.
            return None;
        }
    }

    // 3. Fallback to SSH `USERAUTH_REQUEST` username ONLY in single-user mode
    // (`store.users.is_empty()`). When `ForgeStore` accounts exist, fail closed
    // so an unannotated key cannot impersonate keyless accounts via `request_user`.
    if !store.users.is_empty() {
        return None;
    }
    let req_user = auth.request_user.trim();
    if req_user.is_empty() {
        return None;
    }
    Some(req_user.to_string())
}

/// Enforce `ForgeStore` repository RBAC on SSH `git-upload-pack` / `git-receive-pack` /
/// `git-lfs-authenticate` (`SEC-02`).
///
/// Mirrors `web_ui::auth_api`:
/// - Corrupted `ForgeStore` always fails closed for both reads and writes.
/// - Archived repositories always reject writes (`git-receive-pack` / LFS `upload`).
/// - Single-user mode (`store.users.is_empty()`) stays open.
/// - Public repositories allow reads (`git-upload-pack` / LFS `download`) for any authenticated key.
/// - Private repository reads require an `admin`, `maintainer`, or explicit `store.collaborators`
///   account; writes always require an `admin` or `maintainer` (matching HTTP parity).
fn check_ssh_repo_rbac(
    store: &ForgeStore,
    effective_user: Option<&str>,
    is_write: bool,
) -> Result<(), String> {
    if store.corrupt {
        return Err("forge store is corrupted (fail-closed)".into());
    }
    if is_write && store.archived {
        return Err("repository is archived (read-only)".into());
    }
    if store.users.is_empty() {
        return Ok(());
    }
    let is_private = store.visibility == "private";
    if !is_write && !is_private {
        return Ok(());
    }
    let Some(username) = effective_user else {
        return Err(if is_write {
            "permission denied: SSH key is not bound to a repository write account".into()
        } else {
            "permission denied: private repository requires an authorized SSH user".into()
        });
    };
    let Some(acct) = store.users.iter().find(|u| u.username == username) else {
        return Err(format!(
            "permission denied: SSH user '{username}' is not registered"
        ));
    };
    let is_collaborator = store.collaborators.iter().any(|c| c == username);
    let is_privileged = acct.role == "admin" || acct.role == "maintainer";
    if is_privileged || (!is_write && is_collaborator) {
        Ok(())
    } else if is_write {
        Err(format!(
            "permission denied: role '{}' cannot push to this repository",
            acct.role
        ))
    } else {
        Err(format!(
            "permission denied: role '{}' cannot read private repository",
            acct.role
        ))
    }
}

/// Offline publickey verify Partial: parse authorized_keys + ed25519 verify path.
fn publickey_verify_scaffold(authorized_keys: &Path, host: Option<&HostEd25519>) -> String {
    let mut notes = Vec::new();
    let auth_probe = probe_authorized_keys(authorized_keys);
    notes.push(format!("authorized_keys_probe={auth_probe}"));
    let data = load_authorized_keys_data(authorized_keys);
    notes.push(format!(
        "auth_key_lines={} trusted_cas={}",
        data.user_keys.len(),
        data.trusted_ca_blobs.len()
    ));
    if !data.user_keys.is_empty() {
        notes.push("auth_pubkey_line=parse_ok".into());
    }
    if let Some(h) = host {
        let challenge = Sha256::digest(b"arks-ssh-partial-auth-verify-challenge");
        let sig = h.signing.sign(&challenge);
        match h.signing.verifying_key().verify(&challenge, &sig) {
            Ok(()) => notes.push("auth_verify_selfcheck=ok (host key; offline Partial)".into()),
            Err(e) => notes.push(format!("auth_verify_selfcheck=fail ({e})")),
        }
        // If host pubkey is also listed in authorized_keys, prove authorized verify path.
        let sig_blob = sign_ssh_ed25519(h, &challenge);
        match verify_publickey_against_authorized(
            authorized_keys,
            &h.public_blob,
            &challenge,
            &sig_blob,
        ) {
            Ok(_) => notes.push("auth_authorized_keys_verify=ok (host key listed; Partial)".into()),
            Err(e) => notes.push(format!("auth_authorized_keys_verify=skip ({e})")),
        }
    } else {
        notes.push("auth_verify_selfcheck=skipped (no host key)".into());
    }
    notes.join("; ")
}

fn parse_ssh_ed25519_verifying(blob: &[u8]) -> Option<VerifyingKey> {
    let mut off = 0usize;
    let alg = read_ssh_bytes(blob, &mut off)?;
    if alg.as_slice() != b"ssh-ed25519" {
        return None;
    }
    let pub32 = read_ssh_bytes(blob, &mut off)?;
    if pub32.len() != 32 {
        return None;
    }
    let mut a = [0u8; 32];
    a.copy_from_slice(&pub32);
    VerifyingKey::from_bytes(&a).ok()
}

/// Parse `git-upload-pack`, `git-receive-pack`, or `git-lfs-authenticate` from an SSH `exec` command.
fn parse_git_exec_service(cmd: &str) -> Option<&'static str> {
    if cmd.contains('\0') {
        return None;
    }
    let c = cmd.trim().trim_matches('\'').trim_matches('"');
    let first = c.split_whitespace().next().unwrap_or("");
    let base = first.rsplit('/').next().unwrap_or(first);
    match base {
        "git-upload-pack" | "upload-pack" => Some("git-upload-pack"),
        "git-receive-pack" | "receive-pack" => Some("git-receive-pack"),
        "git-lfs-authenticate" => Some("git-lfs-authenticate"),
        _ => None,
    }
}

/// Split simple shell-quoted words from an SSH `exec` command string (rejecting NUL bytes).
fn split_ssh_exec_args(cmd: &str) -> Result<Vec<String>, String> {
    if cmd.contains('\0') {
        return Err("invalid ssh exec command: NUL byte rejected".into());
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;
    for ch in cmd.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => {
                cur.push(ch);
            }
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                in_token = true;
            }
            None if ch.is_whitespace() => {
                if in_token {
                    out.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            None => {
                cur.push(ch);
                in_token = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in ssh exec command".into());
    }
    if in_token {
        out.push(cur);
    }
    Ok(out)
}

/// Parse `git-lfs-authenticate <repo> <upload|download>` into `(repo_arg, operation)`.
fn parse_lfs_authenticate_args(cmd: &str) -> Result<(String, &'static str), String> {
    let args = split_ssh_exec_args(cmd)?;
    if args.len() != 3 {
        return Err(format!(
            "git-lfs-authenticate expects 2 arguments (<repo> <upload|download>), got {}",
            args.len().saturating_sub(1)
        ));
    }
    let repo_arg = args[1].clone();
    let op = match args[2].as_str() {
        "upload" => "upload",
        "download" => "download",
        other => {
            return Err(format!(
                "git-lfs-authenticate unsupported operation '{other}' (expected upload|download)"
            ));
        }
    };
    Ok((repo_arg, op))
}

/// Strictly validate and sanitize `<repo>` passed to `git-lfs-authenticate` in both
/// single-repo and multi-repo modes. Rejects path traversal (`..`), backslashes (`\`),
/// query/fragment delimiters (`?`, `#`), whitespace, control characters, empty segments,
/// and hidden dot-segments. In single-repo mode, `.` or an empty/`/` path omits the
/// repository path segment (`None` -> `{base}/info/lfs`).
fn sanitize_lfs_repo_arg(repo_arg: &str, is_single_repo: bool) -> Result<Option<String>, String> {
    if repo_arg.contains("..")
        || repo_arg
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '?' | '#'))
    {
        return Err(format!(
            "invalid git-lfs-authenticate repo path: {repo_arg}"
        ));
    }
    let rel = repo_arg.trim_matches('/');
    if rel.is_empty() || rel == "." {
        if is_single_repo {
            return Ok(None);
        }
        return Err(format!(
            "invalid git-lfs-authenticate repo path: {repo_arg}"
        ));
    }
    if rel.contains("//") {
        return Err(format!(
            "invalid git-lfs-authenticate repo path: {repo_arg}"
        ));
    }
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.') {
            return Err(format!(
                "invalid git-lfs-authenticate repo path: {repo_arg}"
            ));
        }
    }
    Ok(Some(rel.to_string()))
}

/// Generate a Git LFS SSH authenticate JSON line and register the ephemeral scoped
/// Bearer token in [`crate::lfs`] for HTTP verification:
/// `{"href":"...","header":{"Authorization":"Bearer ..."},"expires_in":3600}\n`.
fn build_lfs_authenticate_json(
    repo_arg: &str,
    is_single_repo: bool,
    repo_common_dir: &Path,
    op_upload: bool,
    effective_user: Option<&str>,
) -> Result<String, String> {
    let sanitized_rel = sanitize_lfs_repo_arg(repo_arg, is_single_repo)?;
    let base_raw = std::env::var("ARKS_SERVE_LFS_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("ARKS_SERVE_PUBLIC_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "http://127.0.0.1:3000".to_string());
    let base = base_raw.trim().trim_end_matches('/');
    let href = match sanitized_rel {
        Some(rel) => format!("{base}/{rel}/info/lfs"),
        None => format!("{base}/info/lfs"),
    };

    let rng = SystemRandom::new();
    let mut raw_token = [0u8; 32];
    rng.fill(&mut raw_token)
        .map_err(|_| "CSPRNG failure generating LFS bearer token".to_string())?;
    let mut token = String::with_capacity(9 + 64);
    token.push_str(crate::lfs::SSH_LFS_TOKEN_PREFIX);
    for byte in raw_token {
        use std::fmt::Write as _;
        let _ = write!(&mut token, "{byte:02x}");
    }
    crate::lfs::register_ssh_lfs_token_for_user(
        token.clone(),
        repo_common_dir,
        op_upload,
        SSH_LFS_TOKEN_TTL_SECS,
        effective_user,
    );
    let payload = serde_json::json!({
        "href": href,
        "header": {
            "Authorization": format!("Bearer {token}")
        },
        "expires_in": SSH_LFS_TOKEN_TTL_SECS,
    });
    Ok(format!("{payload}\n"))
}

fn extract_ssh_exec_path_arg(exec_cmd: &str) -> Result<String, String> {
    if exec_cmd.contains('\0') {
        return Err("invalid ssh exec command: NUL byte rejected".into());
    }
    let trimmed = exec_cmd.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let _svc = parts.next().unwrap_or("");
    let raw = parts.next().unwrap_or("").trim();
    let unquoted = if (raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2)
        || (raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2)
    {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    if unquoted.contains('\0') {
        return Err("invalid multi-repo ssh path: NUL byte rejected".into());
    }
    Ok(unquoted.to_string())
}

/// Resolve a single repository or multi-repo child under `base_path` from an SSH `exec` command.
///
/// Multi-repo roots (`INT-S04`) accept `<root>/<repo>.git`, `<root>/<repo>`, or
/// `<root>/<repo>/.git`, strictly rejecting `..`, NUL, backslashes, hidden segments,
/// and canonical path escapes (including symlinks outside `base_path`).
fn open_ssh_repo(base_path: &Path, exec_cmd: &str) -> Result<Repository, String> {
    if exec_cmd.contains('\0') {
        return Err("invalid ssh exec command: NUL byte rejected".into());
    }
    // Single-repo mode: `base_path` (or `base_path/.git`) is itself a repository.
    if base_path.join("HEAD").is_file() {
        return Repository::open(base_path)
            .map_err(|e| format!("open repo {}: {e}", base_path.display()));
    }
    let dot_git = base_path.join(".git");
    if dot_git.join("HEAD").is_file() {
        return Repository::open(&dot_git)
            .map_err(|e| format!("open repo {}: {e}", dot_git.display()));
    }

    // Multi-repo root mode: extract and strictly validate target repo under `base_path`.
    let arg = extract_ssh_exec_path_arg(exec_cmd)?;
    if arg.is_empty() || arg.contains("..") || arg.contains('\\') || arg.contains('\0') {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }
    let rel = arg.trim_start_matches('/').trim_end_matches('/');
    if rel.is_empty() || rel.contains("//") {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }
    let mut seg_count = 0usize;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(os) => {
                let Some(seg) = os.to_str() else {
                    return Err(format!("invalid multi-repo ssh path: {arg}"));
                };
                if seg.is_empty()
                    || seg.starts_with('.')
                    || seg.contains("..")
                    || seg.contains('\\')
                    || seg.contains('\0')
                {
                    return Err(format!("invalid multi-repo ssh path: {arg}"));
                }
                seg_count += 1;
            }
            _ => return Err(format!("invalid multi-repo ssh path: {arg}")),
        }
    }
    if seg_count == 0 {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }
    let clean = rel.trim_end_matches(".git");
    if clean.is_empty() || clean.ends_with('/') {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }
    if Path::new(clean)
        .file_name()
        .and_then(|n| n.to_str())
        .is_none_or(|n| n.is_empty() || n.starts_with('.'))
    {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }

    let canon_base = std::fs::canonicalize(base_path)
        .map_err(|e| format!("open repo root {}: {e}", base_path.display()))?;
    let candidates = [
        base_path.join(format!("{clean}.git")),
        base_path.join(clean),
        base_path.join(clean).join(".git"),
    ];
    for candidate in candidates {
        if !candidate.join("HEAD").is_file() {
            continue;
        }
        let canon_cand = std::fs::canonicalize(&candidate)
            .map_err(|e| format!("open repo {}: {e}", candidate.display()))?;
        if !canon_cand.starts_with(&canon_base) || canon_cand == canon_base {
            return Err(format!("invalid multi-repo ssh path (escapes root): {arg}"));
        }
        return Repository::open(&canon_cand)
            .map_err(|e| format!("open repo {}: {e}", canon_cand.display()));
    }
    Err(format!(
        "open repo {}: not found under {}",
        arg,
        base_path.display()
    ))
}

/// Dispatch session `exec` into existing pack stdio paths (Partial; not Claimed SSH channel e2e).
fn dispatch_git_exec_to_pack(repo_path: &Path, exec_cmd: &str) -> Result<String, String> {
    let Some(svc) = parse_git_exec_service(exec_cmd) else {
        return Err(format!("exec not git-upload-pack|receive-pack: {exec_cmd}"));
    };
    let mut repo = open_ssh_repo(repo_path, exec_cmd)?;
    // Empty duplex: proves dispatch wiring into pack entrypoints; real SSH channel IO Partial.
    let mut buf = Cursor::new(Vec::<u8>::new());
    match svc {
        "git-upload-pack" => match upload_pack_stream(&repo, &mut buf) {
            Ok(()) => Ok(
                "channel_exec=git-upload-pack dispatched upload_pack_stream ok \
                 (Partial empty-peer; Claimed SSH channel e2e Missing)"
                    .to_string(),
            ),
            Err(e) => Ok(format!(
                "channel_exec=git-upload-pack dispatch reached upload_pack_stream err={e} \
                 (Partial; empty peer expected; not Claimed)"
            )),
        },
        "git-receive-pack" => {
            let store = ForgeStore::load_shared(repo.common_dir());
            if store.corrupt {
                return Err("forge store is corrupted (fail-closed)".into());
            }
            if store.archived {
                return Err("repository is archived (read-only)".into());
            }
            match receive_pack_stream_as(&mut repo, &mut buf, &Pusher::ssh()) {
                Ok(()) => Ok(
                    "channel_exec=git-receive-pack dispatched receive_pack_stream ok \
                     (Partial empty-peer; Claimed SSH channel e2e Missing)"
                        .to_string(),
                ),
                Err(e) => Ok(format!(
                    "channel_exec=git-receive-pack dispatch reached receive_pack_stream err={e} \
                     (Partial; empty peer expected; not Claimed)"
                )),
            }
        }
        _ => Err(format!("unknown service {svc}")),
    }
}

fn channel_git_hookup_scaffold(repo_path: &Path) -> String {
    let st = path_status(repo_path);
    let up = dispatch_git_exec_to_pack(repo_path, "git-upload-pack '.'");
    let rp = dispatch_git_exec_to_pack(repo_path, "git-receive-pack '.'");
    format!(
        "channel_session=partial_dispatch; repo_path={} ({st}); upload={:?}; receive={:?}; \
         design ≠ Claimed SSH git subsystem e2e",
        repo_path.display(),
        up,
        rp
    )
}

/// Encode the X25519 output string as the positive SSH `mpint K`.
///
/// RFC 8731 §3.1 deliberately reinterprets the returned octets directly as
/// an unsigned fixed-length integer in network byte order; it does not first
/// reverse X25519's little-endian field-element representation.
fn x25519_shared_as_mpint(shared_wire: &[u8; 32]) -> Vec<u8> {
    let magnitude = shared_wire.to_vec();
    let first_nonzero = magnitude
        .iter()
        .position(|b| *b != 0)
        .unwrap_or(magnitude.len());
    let mut value = magnitude[first_nonzero..].to_vec();
    if value.first().is_some_and(|b| b & 0x80 != 0) {
        value.insert(0, 0);
    }
    ssh_string(&value)
}

/// Negotiated SSH key exchange method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectedKex {
    MlKem768X25519,
    Curve25519,
}

impl SelectedKex {
    fn as_str(self) -> &'static str {
        match self {
            Self::MlKem768X25519 => KEX_MLKEM768X25519_SHA256,
            Self::Curve25519 => "curve25519-sha256",
        }
    }
}

/// Negotiated SSH AEAD transport cipher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectedCipher {
    ChaCha20Poly1305,
    Aes256Gcm,
}

impl SelectedCipher {
    fn as_str(self) -> &'static str {
        match self {
            Self::ChaCha20Poly1305 => crate::ssh_pq_crypto::CIPHER_CHACHA20_POLY1305_OPENSSH,
            Self::Aes256Gcm => CIPHER_AES256_GCM_OPENSSH,
        }
    }
}

/// Unified AEAD packet cipher for one direction of an SSH transport.
enum SshCipher {
    ChaCha(OpenSshChaCha),
    Aes256Gcm(Box<OpenSshAes256Gcm>),
}

impl SshCipher {
    fn from_kex(
        kind: SelectedCipher,
        encoded_k: &[u8],
        exchange_hash: &[u8],
        session_id: &[u8],
        client_to_server: bool,
        sequence: u32,
    ) -> Result<Self, String> {
        match kind {
            SelectedCipher::ChaCha20Poly1305 => {
                let letter = if client_to_server { b'C' } else { b'D' };
                let key = derive_ssh_key_sha256(encoded_k, exchange_hash, session_id, letter, 64);
                Ok(Self::ChaCha(OpenSshChaCha::new(&key, sequence)?))
            }
            SelectedCipher::Aes256Gcm => {
                let iv_letter = if client_to_server { b'A' } else { b'B' };
                let key_letter = if client_to_server { b'C' } else { b'D' };
                let iv = derive_ssh_key_sha256(encoded_k, exchange_hash, session_id, iv_letter, 12);
                let key =
                    derive_ssh_key_sha256(encoded_k, exchange_hash, session_id, key_letter, 32);
                Ok(Self::Aes256Gcm(Box::new(OpenSshAes256Gcm::new(&key, &iv)?)))
            }
        }
    }

    fn write_packet(&mut self, stream: &mut TcpStream, payload: &[u8]) -> Result<usize, String> {
        match self {
            Self::ChaCha(c) => {
                c.write_packet(stream, payload)?;
                Ok(payload.len().saturating_add(24))
            }
            Self::Aes256Gcm(c) => c.write_packet(stream, payload),
        }
    }

    fn read_packet(
        &mut self,
        stream: &mut TcpStream,
        max_payload: usize,
    ) -> Result<(Vec<u8>, usize), String> {
        match self {
            Self::ChaCha(c) => {
                let payload = c.read_packet(stream, max_payload)?;
                let wire = payload.len().saturating_add(24);
                Ok((payload, wire))
            }
            Self::Aes256Gcm(c) => {
                let payload = c.open_packet_with_limit(stream, max_payload)?;
                let wire = payload.len().saturating_add(24);
                Ok((payload, wire))
            }
        }
    }
}

fn openssh_chacha(
    encoded_k: &[u8],
    exchange_hash: &[u8],
    client_to_server: bool,
    sequence: u32,
) -> Result<OpenSshChaCha, String> {
    let letter = if client_to_server { b'C' } else { b'D' };
    let key = derive_ssh_key_sha256(encoded_k, exchange_hash, exchange_hash, letter, 64);
    OpenSshChaCha::new(&key, sequence)
}

fn encrypted_transport_selfcheck(encoded_k: &[u8], exchange_hash: &[u8]) -> String {
    let mut c2s = match openssh_chacha(encoded_k, exchange_hash, true, 0) {
        Ok(c) => c,
        Err(e) => return format!("encrypted_transport=selfcheck_fail ({e})"),
    };
    let sample = b"arks-ssh-partial-post-newkeys";
    match c2s.seal_packet(sample).and_then(|packet| {
        let mut peer = openssh_chacha(encoded_k, exchange_hash, true, 0)?;
        let encrypted_length = packet[..4].try_into().map_err(|_| "length")?;
        // The selfcheck knows the deterministic packet body length.
        let body_len = packet.len() - 4 - 16;
        let body = packet[4..4 + body_len].to_vec();
        let tag = packet[4 + body_len..].try_into().map_err(|_| "tag")?;
        peer.open_packet(encrypted_length, body, tag, 65_536)
    }) {
        Ok(pt) if pt == sample => "encrypted_transport=OpenSSH-AEAD packet selfcheck=ok".into(),
        Ok(_) => "encrypted_transport=selfcheck_mismatch".into(),
        Err(e) => format!("encrypted_transport=selfcheck_fail ({e})"),
    }
}

#[cfg(test)]
fn write_encrypted_packet(
    stream: &mut TcpStream,
    cipher: &mut OpenSshChaCha,
    payload: &[u8],
) -> Result<(), String> {
    cipher.write_packet(stream, payload)
}

#[cfg(test)]
fn read_encrypted_packet(
    stream: &mut TcpStream,
    cipher: &mut OpenSshChaCha,
    max: usize,
) -> Result<Vec<u8>, String> {
    cipher.read_packet(stream, max)
}

/// Stateful encrypted SSH transport with automatic RFC 4253 §9 session rekeying.
///
/// Tracks bytes sent/received and elapsed time since the last `SSH_MSG_NEWKEYS`,
/// transparently handling both peer-initiated and server-initiated `SSH_MSG_KEXINIT`
/// rekeying while strictly preserving the original `session_id` (`H_0`) and monotonic
/// packet sequence numbers.
struct SshTransport<'a> {
    stream: &'a mut TcpStream,
    c2s: SshCipher,
    s2c: SshCipher,
    c2s_seq: u32,
    s2c_seq: u32,
    session_id: [u8; 32],
    our_id: String,
    peer_id: String,
    host: Option<HostEd25519>,
    bytes_since_rekey: u64,
    last_rekey: Instant,
    rekey_bytes_limit: u64,
    rekey_duration_limit: Duration,
    rekey_count: u32,
    in_rekey: bool,
    deferred_packets: VecDeque<Vec<u8>>,
}

impl<'a> SshTransport<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        stream: &'a mut TcpStream,
        c2s: SshCipher,
        s2c: SshCipher,
        c2s_seq: u32,
        s2c_seq: u32,
        session_id: [u8; 32],
        our_id: String,
        peer_id: String,
        host: Option<HostEd25519>,
    ) -> Self {
        Self {
            stream,
            c2s,
            s2c,
            c2s_seq,
            s2c_seq,
            session_id,
            our_id,
            peer_id,
            host,
            bytes_since_rekey: 0,
            last_rekey: Instant::now(),
            rekey_bytes_limit: ssh_rekey_bytes_limit(),
            rekey_duration_limit: Duration::from_secs(SSH_DEFAULT_REKEY_SECS),
            rekey_count: 0,
            in_rekey: false,
            deferred_packets: VecDeque::new(),
        }
    }

    #[cfg(test)]
    fn for_test(stream: &'a mut TcpStream, c2s: OpenSshChaCha, s2c: OpenSshChaCha) -> Self {
        Self {
            stream,
            c2s: SshCipher::ChaCha(c2s),
            s2c: SshCipher::ChaCha(s2c),
            c2s_seq: 0,
            s2c_seq: 0,
            session_id: [0u8; 32],
            our_id: "SSH-2.0-arks".into(),
            peer_id: "SSH-2.0-test".into(),
            host: None,
            bytes_since_rekey: 0,
            last_rekey: Instant::now(),
            rekey_bytes_limit: SSH_DEFAULT_REKEY_BYTES,
            rekey_duration_limit: Duration::from_secs(SSH_DEFAULT_REKEY_SECS),
            rekey_count: 0,
            in_rekey: false,
            deferred_packets: VecDeque::new(),
        }
    }

    fn needs_rekey(&self) -> bool {
        !self.in_rekey
            && self.host.is_some()
            && (self.bytes_since_rekey >= self.rekey_bytes_limit
                || self.last_rekey.elapsed() >= self.rekey_duration_limit)
    }

    fn write_raw(&mut self, payload: &[u8]) -> Result<(), String> {
        let written = self.s2c.write_packet(self.stream, payload)?;
        self.s2c_seq = self.s2c_seq.wrapping_add(1);
        self.bytes_since_rekey = self.bytes_since_rekey.saturating_add(written as u64);
        Ok(())
    }

    fn read_raw(&mut self, max_payload: usize) -> Result<Vec<u8>, String> {
        let (payload, read_bytes) = self.c2s.read_packet(self.stream, max_payload)?;
        self.c2s_seq = self.c2s_seq.wrapping_add(1);
        self.bytes_since_rekey = self.bytes_since_rekey.saturating_add(read_bytes as u64);
        Ok(payload)
    }

    fn write_packet(&mut self, payload: &[u8]) -> Result<(), String> {
        if self.needs_rekey() {
            self.initiate_server_rekey()?;
        }
        self.write_raw(payload)
    }

    fn read_packet(&mut self, max_payload: usize) -> Result<Vec<u8>, String> {
        if let Some(pkt) = self.deferred_packets.pop_front() {
            return Ok(pkt);
        }
        loop {
            let pkt = self.read_raw(max_payload)?;
            if pkt.first().copied() == Some(20) {
                self.complete_rekey(pkt, None)?;
                if let Some(deferred) = self.deferred_packets.pop_front() {
                    return Ok(deferred);
                }
                continue;
            }
            return Ok(pkt);
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }

    fn set_read_timeout(&mut self, dur: Option<Duration>) -> std::io::Result<()> {
        self.stream.set_read_timeout(dur)
    }

    fn initiate_server_rekey(&mut self) -> Result<(), String> {
        if self.host.is_none() {
            return Ok(());
        }
        self.in_rekey = true;
        let our_kexinit = build_kexinit_payload(true, false);
        if let Err(e) = self.write_raw(&our_kexinit) {
            self.in_rekey = false;
            return Err(format!("rekey send KEXINIT failed: {e}"));
        }
        // RFC 4253 §7.1: peer may send in-flight non-KEX packets before its KEXINIT arrives;
        // queue those for delivery once rekey finishes.
        for _ in 0..512 {
            let pkt = match self.read_raw(65_536) {
                Ok(p) => p,
                Err(e) => {
                    self.in_rekey = false;
                    return Err(format!("rekey wait peer KEXINIT failed: {e}"));
                }
            };
            match pkt.first().copied() {
                Some(20) => {
                    let res = self.complete_rekey(pkt, Some(our_kexinit));
                    self.in_rekey = false;
                    return res;
                }
                Some(1) => {
                    self.in_rekey = false;
                    return Err("peer disconnected during SSH rekey".into());
                }
                Some(2) | Some(4) => {}
                _ => {
                    self.deferred_packets.push_back(pkt);
                }
            }
        }
        self.in_rekey = false;
        Err("SSH rekey exceeded maximum in-flight packets before peer KEXINIT".into())
    }

    fn complete_rekey(
        &mut self,
        peer_kexinit_raw: Vec<u8>,
        already_sent_our_kexinit: Option<Vec<u8>>,
    ) -> Result<(), String> {
        let Some(host) = self.host.clone() else {
            return Err("cannot rekey without loaded host key".into());
        };
        let was_in_rekey = self.in_rekey;
        self.in_rekey = true;
        let res = self.complete_rekey_inner(&host, peer_kexinit_raw, already_sent_our_kexinit);
        self.in_rekey = was_in_rekey;
        res
    }

    fn complete_rekey_inner(
        &mut self,
        host: &HostEd25519,
        peer_kexinit_raw: Vec<u8>,
        already_sent_our_kexinit: Option<Vec<u8>>,
    ) -> Result<(), String> {
        let our_kexinit = match already_sent_our_kexinit {
            Some(k) => k,
            None => {
                let k = build_kexinit_payload(true, false);
                self.write_raw(&k)?;
                k
            }
        };
        let peer = parse_peer_kexinit(&peer_kexinit_raw)
            .ok_or_else(|| "rekey peer KEXINIT parse failed".to_string())?;
        let (selected_kex, enc_c2s, enc_s2c) = negotiate_algorithms(&peer)?;
        if peer.first_kex_packet_follows && is_wrong_kex_guess(&peer, "ssh-ed25519") {
            let _ = self.read_raw(65_536)?;
        }
        // Read peer's KEX init (msg 30), skipping IGNORE/DEBUG.
        let kex_init_msg = loop {
            let pkt = self.read_raw(8192)?;
            match pkt.first().copied() {
                Some(2) | Some(4) => continue,
                Some(30) => break pkt,
                other => {
                    return Err(format!(
                        "rekey expected KEX_INIT(30), got msg={}",
                        other.unwrap_or(0)
                    ));
                }
            }
        };
        let exchange = compute_server_kex_exchange(
            selected_kex,
            &kex_init_msg,
            host,
            &self.our_id,
            &self.peer_id,
            &our_kexinit,
            &peer_kexinit_raw,
        )?;
        let signature = sign_ssh_ed25519(host, &exchange.exchange_hash);
        let mut reply = Vec::with_capacity(64 + host.public_blob.len() + exchange.s_reply.len());
        reply.push(31); // SSH_MSG_KEX_HYBRID_REPLY / SSH_MSG_KEX_ECDH_REPLY
        reply.extend(ssh_string(&host.public_blob));
        reply.extend(ssh_string(&exchange.s_reply));
        reply.extend(ssh_string(&signature));
        self.write_raw(&reply)?;
        self.write_raw(&[21])?; // SSH_MSG_NEWKEYS
        // Switch outbound cipher immediately after sending NEWKEYS; preserve original session_id
        // (RFC 4253 §9) and monotonic s2c_seq (RFC 4253 §6.4).
        self.s2c = SshCipher::from_kex(
            enc_s2c,
            &exchange.encoded_k,
            &exchange.exchange_hash,
            &self.session_id,
            false,
            self.s2c_seq,
        )?;

        // Wait for peer's SSH_MSG_NEWKEYS (21) under the prior c2s cipher.
        loop {
            let pkt = self.read_raw(4096)?;
            match pkt.first().copied() {
                Some(2) | Some(4) => continue,
                Some(21) => break,
                other => {
                    return Err(format!(
                        "rekey expected NEWKEYS(21), got msg={}",
                        other.unwrap_or(0)
                    ));
                }
            }
        }
        // Switch inbound cipher immediately after receiving NEWKEYS.
        self.c2s = SshCipher::from_kex(
            enc_c2s,
            &exchange.encoded_k,
            &exchange.exchange_hash,
            &self.session_id,
            true,
            self.c2s_seq,
        )?;
        self.bytes_since_rekey = 0;
        self.last_rekey = Instant::now();
        self.rekey_count = self.rekey_count.saturating_add(1);
        Ok(())
    }
}

/// Output of one server-side KEX exchange (initial or rekey).
struct ServerKexOutput {
    /// Wire reply bytes (`Q_S` 32B for Curve25519, `ct || Q_S` 1120B for ML-KEM-768+X25519).
    s_reply: Vec<u8>,
    /// Pre-encoded shared secret (`mpint K` for Curve25519, `string K` 36B for hybrid ML-KEM).
    encoded_k: Vec<u8>,
    /// SHA-256 exchange hash `H`.
    exchange_hash: [u8; 32],
    /// Short hex prefix for diagnostic logging.
    shared_sha256_prefix: [u8; 2],
}

fn compute_server_kex_exchange(
    selected_kex: SelectedKex,
    kex_init_payload: &[u8],
    host: &HostEd25519,
    our_id: &str,
    peer_id: &str,
    our_kexinit: &[u8],
    peer_kexinit: &[u8],
) -> Result<ServerKexOutput, String> {
    if kex_init_payload.first().copied() != Some(30) {
        return Err(format!(
            "unexpected kex msg={}",
            kex_init_payload.first().copied().unwrap_or(0)
        ));
    }
    let mut off = 1usize;
    let client_msg = read_ssh_bytes(kex_init_payload, &mut off)
        .ok_or_else(|| "kex init string short".to_string())?;
    let v_c = peer_id.trim_end_matches(['\r', '\n']).as_bytes();
    let v_s = our_id.trim_end_matches(['\r', '\n']).as_bytes();

    match selected_kex {
        SelectedKex::MlKem768X25519 => {
            let (s_reply, shared_k) = server_reply_mlkem768x25519(&client_msg)?;
            let encoded_k = encode_hybrid_k_string(&shared_k);
            let exchange_hash = compute_mlkem768x25519_exchange_hash(
                v_c,
                v_s,
                peer_kexinit,
                our_kexinit,
                &host.public_blob,
                &client_msg,
                &s_reply,
                &shared_k,
            );
            let digest = Sha256::digest(shared_k);
            Ok(ServerKexOutput {
                s_reply,
                encoded_k,
                exchange_hash,
                shared_sha256_prefix: [digest[0], digest[1]],
            })
        }
        SelectedKex::Curve25519 => {
            if client_msg.len() != 32 {
                return Err(format!("ecdh_peer=bad_q_c_len ({})", client_msg.len()));
            }
            let mut q_c = [0u8; 32];
            q_c.copy_from_slice(&client_msg);
            let peer_pk = PublicKey::from(q_c);
            let secret = StaticSecret::random();
            let q_s = PublicKey::from(&secret);
            let shared = secret.diffie_hellman(&peer_pk);
            if shared.as_bytes().iter().all(|byte| *byte == 0) {
                return Err("ecdh_peer=all_zero_shared_secret (RFC 8731 reject)".into());
            }
            let encoded_k = x25519_shared_as_mpint(shared.as_bytes());
            let mut exchange = Vec::new();
            exchange.extend(ssh_string(v_c));
            exchange.extend(ssh_string(v_s));
            exchange.extend(ssh_string(peer_kexinit));
            exchange.extend(ssh_string(our_kexinit));
            exchange.extend(ssh_string(&host.public_blob));
            exchange.extend(ssh_string(&q_c));
            exchange.extend(ssh_string(q_s.as_bytes()));
            exchange.extend_from_slice(&encoded_k);
            let exchange_hash: [u8; 32] = Sha256::digest(&exchange).into();
            let mut dh = Sha256::new();
            dh.update(b"arks-ssh-partial-peer-ecdh");
            dh.update(shared.as_bytes());
            dh.update(q_s.as_bytes());
            let digest = dh.finalize();
            Ok(ServerKexOutput {
                s_reply: q_s.as_bytes().to_vec(),
                encoded_k,
                exchange_hash,
                shared_sha256_prefix: [digest[0], digest[1]],
            })
        }
    }
}

fn read_non_ignore_packet(
    transport: &mut SshTransport<'_>,
    max_payload: usize,
) -> Result<Vec<u8>, String> {
    loop {
        let pkt = transport.read_packet(max_payload)?;
        match pkt.first().copied() {
            Some(2) | Some(4) | Some(7) => continue, // IGNORE / DEBUG / EXT_INFO
            _ => return Ok(pkt),
        }
    }
}

/// After NEWKEYS: AEAD + automatic rekey + USERAUTH loop + session channel → pack duplex.
#[allow(clippy::too_many_arguments)]
fn continue_after_newkeys(
    stream: &mut TcpStream,
    encoded_k: &[u8],
    exchange_hash: [u8; 32],
    c2s_cipher_kind: SelectedCipher,
    s2c_cipher_kind: SelectedCipher,
    c2s_initial_seq: u32,
    s2c_initial_seq: u32,
    our_id: &str,
    peer_id: &str,
    authorized_keys: &Path,
    repo_path: &Path,
    host: Option<&HostEd25519>,
) -> (SshStage, String) {
    let mut notes = vec![encrypted_transport_selfcheck(encoded_k, &exchange_hash)];
    let c2s = match SshCipher::from_kex(
        c2s_cipher_kind,
        encoded_k,
        &exchange_hash,
        &exchange_hash,
        true,
        c2s_initial_seq,
    ) {
        Ok(c) => c,
        Err(e) => return (SshStage::EncryptedTransport, format!("c2s key error: {e}")),
    };
    let s2c = match SshCipher::from_kex(
        s2c_cipher_kind,
        encoded_k,
        &exchange_hash,
        &exchange_hash,
        false,
        s2c_initial_seq,
    ) {
        Ok(c) => c,
        Err(e) => return (SshStage::EncryptedTransport, format!("s2c key error: {e}")),
    };

    // Stock OpenSSH: SERVICE_REQUEST ssh-userauth → SERVICE_ACCEPT, then one or
    // more USERAUTH_REQUEST (none → publickey query → signed publickey).
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut transport = SshTransport::new(
        stream,
        c2s,
        s2c,
        c2s_initial_seq,
        s2c_initial_seq,
        exchange_hash,
        our_id.to_string(),
        peer_id.to_string(),
        host.cloned(),
    );

    let mut next = read_non_ignore_packet(&mut transport, 65_536);
    if let Ok(payload) = &next {
        if payload.first() == Some(&5) {
            let mut off = 1usize;
            if let Some(service) = read_ssh_bytes(payload, &mut off) {
                let mut accept = vec![6]; // SSH_MSG_SERVICE_ACCEPT
                accept.extend(ssh_string(&service));
                match transport.write_packet(&accept) {
                    Ok(()) => notes.push(format!(
                        "wire_SERVICE_ACCEPT={} (c2s={} s2c={} decrypt+encrypt ok)",
                        String::from_utf8_lossy(&service),
                        c2s_cipher_kind.as_str(),
                        s2c_cipher_kind.as_str(),
                    )),
                    Err(e) => notes.push(format!("wire_SERVICE_ACCEPT=write_err ({e})")),
                }
                next = read_non_ignore_packet(&mut transport, 65_536);
            }
        }
    }

    let mut authed_identity: Option<SshAuthIdentity> = None;
    for round in 0..16 {
        let payload = match next {
            Ok(p) => p,
            Err(e) => {
                notes.push(format!("wire_auth=timeout_or_err round={round} ({e})"));
                break;
            }
        };
        if payload.first() != Some(&50) {
            notes.push(format!(
                "wire_post_newkeys_msg={} (expected USERAUTH=50)",
                payload.first().copied().unwrap_or(0)
            ));
            break;
        }
        notes.push(format!("wire_USERAUTH_REQUEST=seen round={round}"));
        let (identity, auth_note) = handle_userauth_request_partial(
            &payload,
            &transport.session_id.clone(),
            authorized_keys,
            host,
            &mut transport,
        );
        notes.push(auth_note);
        if let Some(id) = identity {
            authed_identity = Some(id);
            break;
        }
        next = read_non_ignore_packet(&mut transport, 65_536);
    }

    let Some(auth_id) = authed_identity else {
        notes.push(publickey_verify_scaffold(authorized_keys, host));
        notes.push(channel_git_hookup_scaffold(repo_path));
        return (SshStage::AuthPublickey, notes.join("; "));
    };

    let res = run_session_channel_pack(&mut transport, repo_path, &auth_id, &mut notes);
    if transport.rekey_count > 0 {
        notes.push(format!("rekey_count={}", transport.rekey_count));
    }
    match res {
        Ok(()) => (SshStage::ChannelSession, notes.join("; ")),
        Err(e) => {
            notes.push(e);
            notes.push(channel_git_hookup_scaffold(repo_path));
            (SshStage::ChannelSession, notes.join("; "))
        }
    }
}

/// SSH session channel + `env` (`GIT_PROTOCOL`) + `exec` → live pack / LFS authenticate.
fn run_session_channel_pack(
    transport: &mut SshTransport<'_>,
    repo_path: &Path,
    auth_id: &SshAuthIdentity,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let mut peer_chan: Option<u32> = None;
    let mut peer_initial_window: u32 = 0;
    let mut peer_max_packet: u32 = SSH_LOCAL_MAX_PACKET;
    let our_chan: u32 = 0;
    let mut exec_cmd: Option<String> = None;
    let mut git_protocol: Option<String> = None;

    for _ in 0..64 {
        let msg = transport
            .read_packet(65_536)
            .map_err(|e| format!("wire_channel=timeout_or_err ({e})"))?;
        match msg.first().copied() {
            Some(90) => {
                // SSH_MSG_CHANNEL_OPEN
                let mut off = 1usize;
                let chan_type = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                let sender = read_u32(&msg, &mut off).unwrap_or(0);
                peer_initial_window = read_u32(&msg, &mut off).unwrap_or(0);
                peer_max_packet = read_u32(&msg, &mut off)
                    .unwrap_or(SSH_LOCAL_MAX_PACKET)
                    .max(1);
                notes.push(format!(
                    "wire_CHANNEL_OPEN={} sender={sender} peer_window={peer_initial_window} peer_max_pkt={peer_max_packet}",
                    String::from_utf8_lossy(&chan_type)
                ));
                if chan_type.as_slice() != b"session" {
                    let mut fail = vec![92]; // CHANNEL_OPEN_FAILURE
                    fail.extend_from_slice(&sender.to_be_bytes());
                    fail.extend_from_slice(&2u32.to_be_bytes()); // SSH_OPEN_ADMINISTRATIVELY_PROHIBITED
                    fail.extend(ssh_string(b"only session"));
                    fail.extend(ssh_string(b""));
                    let _ = transport.write_packet(&fail);
                    return Err("channel_open=non_session".into());
                }
                peer_chan = Some(sender);
                let mut conf = vec![91]; // CHANNEL_OPEN_CONFIRMATION
                conf.extend_from_slice(&sender.to_be_bytes());
                conf.extend_from_slice(&our_chan.to_be_bytes());
                conf.extend_from_slice(&SSH_LOCAL_INITIAL_WINDOW.to_be_bytes());
                conf.extend_from_slice(&SSH_LOCAL_MAX_PACKET.to_be_bytes());
                transport
                    .write_packet(&conf)
                    .map_err(|e| format!("channel_open_confirm=write_err ({e})"))?;
            }
            Some(93) => {
                // RFC 4254 SSH_MSG_CHANNEL_WINDOW_ADJUST received prior to exec.
                let mut off = 1usize;
                let _recip = read_u32(&msg, &mut off).unwrap_or(0);
                let bytes_to_add = read_u32(&msg, &mut off).unwrap_or(0);
                peer_initial_window = peer_initial_window.saturating_add(bytes_to_add);
            }
            Some(98) => {
                // CHANNEL_REQUEST
                let mut off = 1usize;
                let recip = read_u32(&msg, &mut off).unwrap_or(0);
                let req = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                let want_reply = msg.get(off).copied().unwrap_or(0) != 0;
                if off < msg.len() {
                    off += 1;
                }
                if recip != our_chan {
                    notes.push(format!("wire_CHANNEL_REQUEST=wrong_recip={recip}"));
                }
                if req.as_slice() == b"exec" {
                    let cmd = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                    let cmd_s = String::from_utf8_lossy(&cmd).into_owned();
                    notes.push(format!("wire_CHANNEL_REQUEST_exec={cmd_s}"));
                    if want_reply {
                        let mut ok = vec![99]; // CHANNEL_SUCCESS
                        ok.extend_from_slice(&peer_chan.unwrap_or(0).to_be_bytes());
                        transport
                            .write_packet(&ok)
                            .map_err(|e| format!("channel_success=write_err ({e})"))?;
                    }
                    exec_cmd = Some(cmd_s);
                    break;
                }
                if req.as_slice() == b"env" {
                    let var_name = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                    let var_value = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                    if var_name.as_slice() == b"GIT_PROTOCOL" {
                        let val_s = String::from_utf8_lossy(&var_value).into_owned();
                        notes.push(format!("wire_CHANNEL_REQUEST_env=GIT_PROTOCOL={val_s}"));
                        git_protocol = Some(val_s);
                    } else {
                        notes.push(format!(
                            "wire_CHANNEL_REQUEST_env={}",
                            String::from_utf8_lossy(&var_name)
                        ));
                    }
                    if want_reply {
                        let mut ok = vec![99]; // CHANNEL_SUCCESS
                        ok.extend_from_slice(&peer_chan.unwrap_or(0).to_be_bytes());
                        transport
                            .write_packet(&ok)
                            .map_err(|e| format!("channel_env_success=write_err ({e})"))?;
                    }
                    continue;
                }
                if req.as_slice() == b"subsystem" {
                    // git uses exec, not subsystem; refuse cleanly.
                    notes.push("wire_CHANNEL_REQUEST_subsystem=refused".into());
                    if want_reply {
                        let mut fail = vec![100];
                        fail.extend_from_slice(&peer_chan.unwrap_or(0).to_be_bytes());
                        let _ = transport.write_packet(&fail);
                    }
                    continue;
                }
                notes.push(format!(
                    "wire_CHANNEL_REQUEST_ack={}",
                    String::from_utf8_lossy(&req)
                ));
                if want_reply {
                    let mut ok = vec![99]; // CHANNEL_SUCCESS
                    ok.extend_from_slice(&peer_chan.unwrap_or(0).to_be_bytes());
                    let _ = transport.write_packet(&ok);
                }
            }
            Some(1) => {
                notes.push("wire_channel_peer_disconnect".into());
                break;
            }
            Some(96) | Some(97) => {
                notes.push(format!(
                    "wire_channel_early_eof_or_close={}",
                    msg.first().copied().unwrap_or(0)
                ));
                break;
            }
            Some(2) | Some(4) => {
                // ignore / debug
            }
            other => {
                notes.push(format!("wire_channel_msg={}", other.unwrap_or(0)));
            }
        }
    }

    let Some(peer) = peer_chan else {
        return Err("channel_open=missing".into());
    };
    let Some(cmd) = exec_cmd else {
        return Err("channel_exec=missing".into());
    };

    let exit_code: u32 = if parse_git_exec_service(&cmd).is_some() {
        let mut pipe = SshChannelPipe {
            transport,
            peer_channel: peer,
            max_data: (peer_max_packet as usize).clamp(1, 16_384),
            local_window_remaining: SSH_LOCAL_INITIAL_WINDOW,
            local_window_consumed: 0,
            peer_window_remaining: peer_initial_window,
            inbox: VecDeque::new(),
            eof: false,
            closed: false,
        };
        match dispatch_git_exec_live(repo_path, &cmd, git_protocol.as_deref(), auth_id, &mut pipe) {
            Ok(pack_note) => {
                notes.push(pack_note);
                0
            }
            Err(e) => {
                notes.push(e);
                1
            }
        }
    } else if cmd.trim() == "true" || cmd.trim().is_empty() {
        // B1 OpenSSH probe uses `ssh … true`; succeed with empty body.
        notes.push("channel_exec=true_ok".into());
        0
    } else {
        notes.push(format!("channel_exec=unsupported ({cmd})"));
        127
    };

    // Stock OpenSSH/git require exit-status before EOF/CLOSE or the client
    // treats the remote command as failed (clone_rc=128) even after a good pack.
    send_channel_exit_status(transport, peer, exit_code)?;
    let mut eof_pkt = vec![96]; // CHANNEL_EOF
    eof_pkt.extend_from_slice(&peer.to_be_bytes());
    transport
        .write_packet(&eof_pkt)
        .map_err(|e| format!("channel_eof=write_err ({e})"))?;
    let mut close_pkt = vec![97]; // CHANNEL_CLOSE
    close_pkt.extend_from_slice(&peer.to_be_bytes());
    transport
        .write_packet(&close_pkt)
        .map_err(|e| format!("channel_close=write_err ({e})"))?;
    // Ensure CHANNEL_DATA / exit-status reached the peer before TCP teardown.
    let _ = transport.flush();
    // Drain a short window for the client's CHANNEL_CLOSE so git does not
    // report "Connection closed by remote host" after a successful pack.
    let _ = transport.set_read_timeout(Some(Duration::from_millis(500)));
    for _ in 0..8 {
        match transport.read_packet(65_536) {
            Ok(msg) if msg.first() == Some(&97) || msg.first() == Some(&96) => break,
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    if exit_code == 0 {
        Ok(())
    } else {
        Err(format!("channel_exec=exit_status={exit_code}"))
    }
}

fn send_channel_exit_status(
    transport: &mut SshTransport<'_>,
    peer_channel: u32,
    code: u32,
) -> Result<(), String> {
    let mut pkt = vec![98]; // SSH_MSG_CHANNEL_REQUEST
    pkt.extend_from_slice(&peer_channel.to_be_bytes());
    pkt.extend(ssh_string(b"exit-status"));
    pkt.push(0); // want_reply = false
    pkt.extend_from_slice(&code.to_be_bytes());
    transport
        .write_packet(&pkt)
        .map_err(|e| format!("exit_status=write_err ({e})"))
}

fn send_channel_window_adjust(
    transport: &mut SshTransport<'_>,
    peer_channel: u32,
    bytes_to_add: u32,
) -> Result<(), String> {
    let mut pkt = Vec::with_capacity(9);
    pkt.push(93); // SSH_MSG_CHANNEL_WINDOW_ADJUST (RFC 4254 §5.2)
    pkt.extend_from_slice(&peer_channel.to_be_bytes());
    pkt.extend_from_slice(&bytes_to_add.to_be_bytes());
    transport
        .write_packet(&pkt)
        .map_err(|e| format!("window_adjust=write_err ({e})"))
}

/// Duplex adapter: SSH CHANNEL_DATA ↔ Read+Write for pack sessions, enforcing
/// bidirectional RFC 4254 `SSH_MSG_CHANNEL_WINDOW_ADJUST` flow control (`NET-02`)
/// and transparent mid-session rekeying via [`SshTransport`].
struct SshChannelPipe<'a, 'b> {
    transport: &'a mut SshTransport<'b>,
    peer_channel: u32,
    max_data: usize,
    local_window_remaining: u32,
    local_window_consumed: u32,
    peer_window_remaining: u32,
    inbox: VecDeque<u8>,
    eof: bool,
    closed: bool,
}

impl SshChannelPipe<'_, '_> {
    fn consume_local_window(&mut self, bytes: usize) -> std::io::Result<()> {
        let delta = u32::try_from(bytes).unwrap_or(u32::MAX);
        self.local_window_remaining = self.local_window_remaining.saturating_sub(delta);
        self.local_window_consumed = self.local_window_consumed.saturating_add(delta);
        if self.local_window_consumed >= SSH_LOCAL_WINDOW_REFILL_THRESHOLD
            || (self.local_window_remaining < SSH_LOCAL_WINDOW_REFILL_THRESHOLD
                && self.local_window_consumed > 0)
        {
            let add = self.local_window_consumed;
            send_channel_window_adjust(self.transport, self.peer_channel, add)
                .map_err(std::io::Error::other)?;
            self.local_window_remaining = self.local_window_remaining.saturating_add(add);
            self.local_window_consumed = 0;
        }
        Ok(())
    }

    /// Read and dispatch one incoming encrypted SSH packet, updating inbox,
    /// local/peer flow-control windows, rekey state, and EOF/CLOSE flags.
    fn pump_one_packet(&mut self) -> std::io::Result<()> {
        let msg = self
            .transport
            .read_packet(65_536)
            .map_err(std::io::Error::other)?;
        match msg.first().copied() {
            Some(1) => {
                // SSH_MSG_DISCONNECT (RFC 4253 §11.1): peer terminated transport.
                self.eof = true;
                self.closed = true;
            }
            Some(94) => {
                // SSH_MSG_CHANNEL_DATA
                let mut off = 1usize;
                let _recip = read_u32(&msg, &mut off).unwrap_or(0);
                if let Some(data) = read_ssh_bytes(&msg, &mut off) {
                    let n = data.len();
                    if self.inbox.len().saturating_add(n) > SSH_CHANNEL_INBOX_MAX_BYTES {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!(
                                "SSH channel inbox exceeded {SSH_CHANNEL_INBOX_MAX_BYTES}-byte cap"
                            ),
                        ));
                    }
                    self.inbox.extend(data);
                }
            }
            Some(95) => {
                // SSH_MSG_CHANNEL_EXTENDED_DATA also consumes local window per RFC 4254 §5.2.
                let mut off = 1usize;
                let _recip = read_u32(&msg, &mut off).unwrap_or(0);
                let _data_type = read_u32(&msg, &mut off).unwrap_or(0);
                if let Some(data) = read_ssh_bytes(&msg, &mut off) {
                    self.consume_local_window(data.len())?;
                }
            }
            Some(93) => {
                // SSH_MSG_CHANNEL_WINDOW_ADJUST from peer increases our send budget.
                let mut off = 1usize;
                let _recip = read_u32(&msg, &mut off).unwrap_or(0);
                let bytes_to_add = read_u32(&msg, &mut off).unwrap_or(0);
                self.peer_window_remaining =
                    self.peer_window_remaining.saturating_add(bytes_to_add);
            }
            Some(96) => {
                // SSH_MSG_CHANNEL_EOF closes peer->server data; peer may still send WINDOW_ADJUST.
                self.eof = true;
            }
            Some(97) => {
                // SSH_MSG_CHANNEL_CLOSE terminates both directions.
                self.eof = true;
                self.closed = true;
            }
            Some(98) => {
                // Unexpected late request — fail if want_reply.
                let mut off = 1usize;
                let _ = read_u32(&msg, &mut off);
                let _ = read_ssh_bytes(&msg, &mut off);
                let want_reply = msg.get(off).copied().unwrap_or(0) != 0;
                if want_reply {
                    let mut fail = vec![100];
                    fail.extend_from_slice(&self.peer_channel.to_be_bytes());
                    let _ = self.transport.write_packet(&fail);
                }
            }
            Some(2) | Some(4) => {}
            _ => {}
        }
        Ok(())
    }

    /// Best-effort stderr diagnostic over `SSH_MSG_CHANNEL_EXTENDED_DATA` (stderr=1).
    fn send_stderr_notice(&mut self, msg: &str) {
        if msg.is_empty() || self.closed {
            return;
        }
        let data = msg.as_bytes();
        let allowed = usize::try_from(self.peer_window_remaining).unwrap_or(usize::MAX);
        let chunk = data.len().min(self.max_data.max(1)).min(allowed);
        if chunk == 0 {
            return;
        }
        let mut pkt = vec![95]; // SSH_MSG_CHANNEL_EXTENDED_DATA
        pkt.extend_from_slice(&self.peer_channel.to_be_bytes());
        pkt.extend_from_slice(&1u32.to_be_bytes()); // SSH_EXTENDED_DATA_STDERR
        pkt.extend(ssh_string(&data[..chunk]));
        if self.transport.write_packet(&pkt).is_ok() {
            self.peer_window_remaining = self
                .peer_window_remaining
                .saturating_sub(u32::try_from(chunk).unwrap_or(u32::MAX));
        }
    }
}

impl Read for SshChannelPipe<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.inbox.is_empty() && !self.eof {
            self.pump_one_packet()?;
        }
        if self.inbox.is_empty() {
            return Ok(0);
        }
        let n = self.inbox.read(buf)?;
        if n > 0 && !self.eof && !self.closed {
            self.consume_local_window(n)?;
        }
        Ok(n)
    }
}

impl Write for SshChannelPipe<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "SSH peer disconnected or closed channel",
            ));
        }
        while self.peer_window_remaining == 0 {
            if self.closed {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "SSH peer closed channel with zero send window",
                ));
            }
            self.pump_one_packet()?;
        }
        if self.closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "SSH peer disconnected or closed channel",
            ));
        }
        let allowed = usize::try_from(self.peer_window_remaining).unwrap_or(usize::MAX);
        let chunk = buf.len().min(self.max_data.max(1)).min(allowed);
        let mut pkt = vec![94]; // CHANNEL_DATA
        pkt.extend_from_slice(&self.peer_channel.to_be_bytes());
        pkt.extend(ssh_string(&buf[..chunk]));
        self.transport
            .write_packet(&pkt)
            .map_err(std::io::Error::other)?;
        self.peer_window_remaining = self
            .peer_window_remaining
            .saturating_sub(u32::try_from(chunk).unwrap_or(u32::MAX));
        Ok(chunk)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.transport.flush()
    }
}

fn dispatch_git_exec_live(
    repo_path: &Path,
    exec_cmd: &str,
    git_protocol: Option<&str>,
    auth_id: &SshAuthIdentity,
    pipe: &mut SshChannelPipe<'_, '_>,
) -> Result<String, String> {
    let Some(svc) = parse_git_exec_service(exec_cmd) else {
        return Err(format!(
            "exec not git-upload-pack|receive-pack|git-lfs-authenticate: {exec_cmd}"
        ));
    };

    let (repo_lookup_cmd, lfs_args) = if svc == "git-lfs-authenticate" {
        let (repo_arg, op) = parse_lfs_authenticate_args(exec_cmd)?;
        (
            format!("git-lfs-authenticate '{repo_arg}'"),
            Some((repo_arg, op)),
        )
    } else {
        (exec_cmd.to_string(), None)
    };

    let mut repo = open_ssh_repo(repo_path, &repo_lookup_cmd)?;
    let is_single_repo =
        repo_path.join("HEAD").is_file() || repo_path.join(".git").join("HEAD").is_file();
    let global_dir = crate::web_ui::multi_repo_auth_dir(repo_path);
    if !is_single_repo && repo.common_dir() != repo_path && global_dir.exists() {
        let global_store = ForgeStore::load_shared(&global_dir);
        if global_store.corrupt {
            let reason = "global forge store is corrupted (fail-closed)".to_string();
            pipe.send_stderr_notice(&format!("remote: {reason}\n"));
            return Err(reason);
        }
        crate::web_ui::sync_global_auth_into_repo(repo_path, repo.common_dir());
    }
    let store = ForgeStore::load_shared(repo.common_dir());
    let effective_user = resolve_ssh_identity(&store, auth_id);
    match svc {
        "git-upload-pack" => {
            if let Err(reason) = check_ssh_repo_rbac(&store, effective_user.as_deref(), false) {
                pipe.send_stderr_notice(&format!("remote: {reason}\n"));
                return Err(reason);
            }
            match upload_pack_stream_with_protocol(&repo, pipe, git_protocol) {
                Ok(()) => Ok(
                    "channel_exec=git-upload-pack live upload_pack_stream ok (OpenSSH channel)"
                        .into(),
                ),
                Err(e) => Err(format!("channel_exec=git-upload-pack live err={e}")),
            }
        }
        "git-receive-pack" => {
            if let Err(reason) = check_ssh_repo_rbac(&store, effective_user.as_deref(), true) {
                pipe.send_stderr_notice(&format!("remote: {reason}\n"));
                return Err(reason);
            }
            let pusher = match effective_user {
                Some(ref user) => Pusher::ssh_user(user.as_str()),
                None => Pusher::ssh(),
            };
            match receive_pack_stream_as(&mut repo, pipe, &pusher) {
                Ok(()) => Ok(
                    "channel_exec=git-receive-pack live receive_pack_stream ok (OpenSSH channel)"
                        .into(),
                ),
                Err(e) => Err(format!("channel_exec=git-receive-pack live err={e}")),
            }
        }
        "git-lfs-authenticate" => {
            let Some((repo_arg, op)) = lfs_args else {
                return Err("git-lfs-authenticate missing parsed arguments".into());
            };
            let is_write = op == "upload";
            if let Err(reason) = check_ssh_repo_rbac(&store, effective_user.as_deref(), is_write) {
                pipe.send_stderr_notice(&format!("remote: {reason}\n"));
                return Err(reason);
            }
            let json_line = match build_lfs_authenticate_json(
                &repo_arg,
                is_single_repo,
                repo.common_dir(),
                is_write,
                effective_user.as_deref(),
            ) {
                Ok(line) => line,
                Err(reason) => {
                    pipe.send_stderr_notice(&format!("remote: {reason}\n"));
                    return Err(reason);
                }
            };
            pipe.write_all(json_line.as_bytes())
                .map_err(|e| format!("git-lfs-authenticate write err={e}"))?;
            pipe.flush()
                .map_err(|e| format!("git-lfs-authenticate flush err={e}"))?;
            Ok(format!("channel_exec=git-lfs-authenticate op={op} ok"))
        }
        _ => Err(format!("unknown service {svc}")),
    }
}

/// Handle one USERAUTH_REQUEST. Returns `(authenticated_identity, notes)`.
fn handle_userauth_request_partial(
    payload: &[u8],
    session_id: &[u8],
    authorized_keys: &Path,
    host: Option<&HostEd25519>,
    transport: &mut SshTransport<'_>,
) -> (Option<SshAuthIdentity>, String) {
    // SSH_MSG_USERAUTH_REQUEST: 50 || string user || string service || string method || …
    let mut off = 1usize;
    let user = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let service = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let method = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let request_user = String::from_utf8_lossy(&user).trim().to_string();
    let mut notes = format!(
        "auth_user={} service={} method={}",
        request_user,
        String::from_utf8_lossy(&service),
        String::from_utf8_lossy(&method)
    );
    if method.as_slice() != b"publickey" {
        notes.push_str("; auth=refuse_non_publickey");
        let mut failure = vec![51]; // SSH_MSG_USERAUTH_FAILURE
        failure.extend(ssh_name_list(&["publickey"]));
        failure.push(0); // partial success = false
        let _ = transport.write_packet(&failure);
        return (None, notes);
    }
    if off >= payload.len() {
        notes.push_str("; auth=publickey_short");
        let mut failure = vec![51];
        failure.extend(ssh_name_list(&["publickey"]));
        failure.push(0);
        let _ = transport.write_packet(&failure);
        return (None, notes);
    }
    let has_sig = payload[off] != 0;
    off += 1;
    let alg = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let pubkey = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let alg_str = String::from_utf8_lossy(&alg).into_owned();
    notes.push_str(&format!("; alg={alg_str} has_sig={has_sig}"));
    if !has_sig {
        let ok = is_publickey_or_cert_authorized(authorized_keys, &alg_str, &pubkey, &request_user);
        notes.push_str(&format!("; auth_pubkey_query_authorized={ok}"));
        if ok {
            let mut pk_ok = vec![60]; // SSH_MSG_USERAUTH_PK_OK
            pk_ok.extend(ssh_string(&alg));
            pk_ok.extend(ssh_string(&pubkey));
            let _ = transport.write_packet(&pk_ok);
        } else {
            let mut failure = vec![51];
            failure.extend(ssh_name_list(&["publickey"]));
            failure.push(0);
            let _ = transport.write_packet(&failure);
        }
        return (None, notes);
    }
    let signed_request_end = off;
    let sig = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let mut challenge = ssh_string(session_id);
    challenge.extend_from_slice(&payload[..signed_request_end]);
    match verify_userauth_publickey_or_cert(
        authorized_keys,
        &alg_str,
        &pubkey,
        &request_user,
        &challenge,
        &sig,
    ) {
        Ok((key_comment_user, effective_pubkey)) => {
            notes.push_str("; auth_publickey_verify=ok");
            let _ = transport.write_packet(&[52]); // USERAUTH_SUCCESS
            let id = SshAuthIdentity {
                request_user,
                key_comment_user,
                public_blob: effective_pubkey,
            };
            (Some(id), notes)
        }
        Err(e) => {
            // Offline scaffold note only — must not invent wire auth success.
            if let Some(h) = host {
                let ch = Sha256::digest(b"arks-ssh-partial-wire-auth-fallback");
                let sig_blob = sign_ssh_ed25519(h, &ch);
                match verify_publickey_against_authorized(
                    authorized_keys,
                    &h.public_blob,
                    &ch,
                    &sig_blob,
                ) {
                    Ok(_) => notes.push_str(
                        "; auth_publickey_verify=wire_sig_fail but authorized_keys path ok offline Partial",
                    ),
                    Err(_) => notes.push_str(&format!("; auth_publickey_verify=fail ({e})")),
                }
            } else {
                notes.push_str(&format!("; auth_publickey_verify=fail ({e})"));
            }
            let mut failure = vec![51];
            failure.extend(ssh_name_list(&["publickey"]));
            failure.push(0);
            let _ = transport.write_packet(&failure);
            (None, notes)
        }
    }
}

/// Per RFC 4253 §7.1, a client's `first_kex_packet_follows` guess is right iff
/// its first offered KEX algorithm matches the server's first offered KEX
/// (`mlkem768x25519-sha256`) AND its first offered host-key algorithm matches
/// the server's first offered host-key algorithm.
fn is_wrong_kex_guess(peer: &PeerKexInit, server_first_hostkey: &str) -> bool {
    let kex_match = peer.kex.first().map(String::as_str) == Some(KEX_MLKEM768X25519_SHA256);
    let hostkey_match = peer.hostkey.first().map(String::as_str) == Some(server_first_hostkey);
    !(kex_match && hostkey_match)
}

/// Attempt peer KEX (`mlkem768x25519-sha256` or `curve25519-sha256`) + host-key sign + NEWKEYS.
#[allow(clippy::too_many_arguments)]
fn try_peer_kex_and_sign(
    stream: &mut TcpStream,
    peer: &PeerKexInit,
    selected_kex: SelectedKex,
    enc_c2s: SelectedCipher,
    enc_s2c: SelectedCipher,
    host: Option<&HostEd25519>,
    our_id: &str,
    peer_id: &str,
    our_kexinit: &[u8],
    peer_kexinit: &[u8],
    authorized_keys: &Path,
    repo_path: &Path,
) -> (SshStage, String) {
    let mut c2s_seq: u32 = 1; // KEXINIT already received
    let mut s2c_seq: u32 = 1; // KEXINIT already sent
    let strict_kex = peer
        .kex
        .iter()
        .any(|name| name == crate::ssh_pq_crypto::KEX_STRICT_CLIENT_OPENSSH);
    let server_first_hostkey = if host.is_some() {
        "ssh-ed25519"
    } else {
        "arks-partial-missing-hostkey-sign"
    };

    if peer.first_kex_packet_follows && is_wrong_kex_guess(peer, server_first_hostkey) {
        if let Err(e) = read_ssh_packet(stream, 65_536) {
            return (SshStage::Ecdh, format!("kex_peer=discard_guess_err ({e})"));
        }
        c2s_seq = c2s_seq.wrapping_add(1);
    }

    let payload = match read_ssh_packet(stream, 8192) {
        Ok(p) => {
            c2s_seq = c2s_seq.wrapping_add(1);
            p
        }
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
        {
            return (SshStage::Ecdh, "kex_peer=timeout (no KEX_INIT)".into());
        }
        Err(e) => return (SshStage::Ecdh, format!("kex_peer=err ({e})")),
    };

    let Some(host) = host else {
        return (
            SshStage::HostKeySign,
            "stop=host_key_sign Missing (no loadable ed25519 host key; KEX_REPLY withheld)".into(),
        );
    };

    let exchange = match compute_server_kex_exchange(
        selected_kex,
        &payload,
        host,
        our_id,
        peer_id,
        our_kexinit,
        peer_kexinit,
    ) {
        Ok(ex) => ex,
        Err(e) => return (SshStage::Ecdh, e),
    };

    let mut notes = vec![format!(
        "kex_peer={} shared_ok shared_sha256={:02x}{:02x}…",
        selected_kex.as_str(),
        exchange.shared_sha256_prefix[0],
        exchange.shared_sha256_prefix[1],
    )];

    let signature = sign_ssh_ed25519(host, &exchange.exchange_hash);
    let mut reply = Vec::new();
    reply.push(31); // SSH_MSG_KEX_HYBRID_REPLY / SSH_MSG_KEX_ECDH_REPLY
    reply.extend(ssh_string(&host.public_blob));
    reply.extend(ssh_string(&exchange.s_reply));
    reply.extend(ssh_string(&signature));
    if let Err(e) = write_ssh_packet(stream, &reply) {
        notes.push(format!("host_key_sign=reply_write_err ({e})"));
        return (SshStage::HostKeySign, notes.join("; "));
    }
    s2c_seq = s2c_seq.wrapping_add(1);
    notes.push("host_key_sign=ed25519_KEX_REPLY_sent".into());

    // SSH_MSG_NEWKEYS (cleartext), then switch to negotiated AEAD cipher.
    if let Err(e) = write_ssh_packet(stream, &[21]) {
        notes.push(format!("newkeys=write_err ({e})"));
        return (SshStage::NewKeys, notes.join("; "));
    }
    s2c_seq = s2c_seq.wrapping_add(1);
    notes.push("newkeys=sent".into());
    match read_ssh_packet(stream, 256) {
        Ok(p) if p.len() == 1 && p[0] == 21 => {
            c2s_seq = c2s_seq.wrapping_add(1);
            notes.push("newkeys=peer_ok".into());
        }
        Ok(p) => {
            c2s_seq = c2s_seq.wrapping_add(1);
            notes.push(format!(
                "newkeys=peer_msg={}",
                p.first().copied().unwrap_or(0)
            ));
            if strict_kex {
                notes.push("strict_kex=unexpected_pre_newkeys_packet_fail_closed".into());
                return (SshStage::NewKeys, notes.join("; "));
            }
        }
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
        {
            notes.push("newkeys=peer_timeout".into());
            if strict_kex {
                notes.push("strict_kex=newkeys_read_err_fail_closed".into());
                return (SshStage::NewKeys, notes.join("; "));
            }
        }
        Err(e) => {
            notes.push(format!("newkeys=peer_err ({e})"));
            if strict_kex {
                notes.push("strict_kex=newkeys_read_err_fail_closed".into());
                return (SshStage::NewKeys, notes.join("; "));
            }
        }
    }

    if strict_kex {
        c2s_seq = 0;
        s2c_seq = 0;
    }
    notes.push(format!(
        "strict_kex={strict_kex} c2s_seq={c2s_seq} s2c_seq={s2c_seq}"
    ));
    let (stage, post) = continue_after_newkeys(
        stream,
        &exchange.encoded_k,
        exchange.exchange_hash,
        enc_c2s,
        enc_s2c,
        c2s_seq,
        s2c_seq,
        our_id,
        peer_id,
        authorized_keys,
        repo_path,
        Some(host),
    );
    notes.push(post);
    (stage, notes.join("; "))
}

struct PeerKexInit {
    kex: Vec<String>,
    hostkey: Vec<String>,
    enc_c2s: Vec<String>,
    enc_s2c: Vec<String>,
    #[allow(dead_code)]
    mac_c2s: Vec<String>,
    #[allow(dead_code)]
    mac_s2c: Vec<String>,
    first_kex_packet_follows: bool,
}

fn parse_peer_kexinit(payload: &[u8]) -> Option<PeerKexInit> {
    if payload.first().copied()? != 20 {
        return None;
    }
    let mut off = 1 + 16; // type + cookie
    let kex = read_ssh_name_list(payload, &mut off)?;
    let hostkey = read_ssh_name_list(payload, &mut off)?;
    let enc_c2s = read_ssh_name_list(payload, &mut off)?;
    let enc_s2c = read_ssh_name_list(payload, &mut off)?;
    let mac_c2s = read_ssh_name_list(payload, &mut off)?;
    let mac_s2c = read_ssh_name_list(payload, &mut off)?;
    let _compression_c2s = read_ssh_name_list(payload, &mut off)?;
    let _compression_s2c = read_ssh_name_list(payload, &mut off)?;
    let _languages_c2s = read_ssh_name_list(payload, &mut off)?;
    let _languages_s2c = read_ssh_name_list(payload, &mut off)?;
    if off + 5 > payload.len() {
        return None;
    }
    let first_kex_packet_follows = payload[off] != 0;
    Some(PeerKexInit {
        kex,
        hostkey,
        enc_c2s,
        enc_s2c,
        mac_c2s,
        mac_s2c,
        first_kex_packet_follows,
    })
}

/// Select KEX and c2s/s2c AEAD ciphers in client preference order per RFC 4253 §7.1.
fn negotiate_algorithms(
    peer: &PeerKexInit,
) -> Result<(SelectedKex, SelectedCipher, SelectedCipher), String> {
    let kex = peer
        .kex
        .iter()
        .find_map(|n| match n.as_str() {
            KEX_MLKEM768X25519_SHA256 => Some(SelectedKex::MlKem768X25519),
            "curve25519-sha256" | crate::ssh_pq_crypto::KEX_CURVE25519_LIBSSH => {
                Some(SelectedKex::Curve25519)
            }
            _ => None,
        })
        .ok_or_else(|| "no common KEX algorithm".to_string())?;
    let enc_c2s = peer
        .enc_c2s
        .iter()
        .find_map(|n| match n.as_str() {
            crate::ssh_pq_crypto::CIPHER_CHACHA20_POLY1305_OPENSSH => {
                Some(SelectedCipher::ChaCha20Poly1305)
            }
            CIPHER_AES256_GCM_OPENSSH => Some(SelectedCipher::Aes256Gcm),
            _ => None,
        })
        .ok_or_else(|| "no common c2s AEAD cipher".to_string())?;
    let enc_s2c = peer
        .enc_s2c
        .iter()
        .find_map(|n| match n.as_str() {
            crate::ssh_pq_crypto::CIPHER_CHACHA20_POLY1305_OPENSSH => {
                Some(SelectedCipher::ChaCha20Poly1305)
            }
            CIPHER_AES256_GCM_OPENSSH => Some(SelectedCipher::Aes256Gcm),
            _ => None,
        })
        .ok_or_else(|| "no common s2c AEAD cipher".to_string())?;
    Ok((kex, enc_c2s, enc_s2c))
}

fn run_kex_stages(
    stream: &mut TcpStream,
    host: Option<&HostEd25519>,
    our_id: &str,
    peer_id: &str,
    authorized_keys: &Path,
    repo_path: &Path,
) -> (SshStage, String) {
    let mut notes = Vec::new();
    let advertise = host.is_some();
    let our_kexinit = build_kexinit_payload(advertise, true);

    if let Err(e) = write_ssh_packet(stream, &our_kexinit) {
        return (SshStage::KexInit, format!("kexinit=write_err ({e})"));
    }
    let peer_payload = match read_ssh_packet(stream, 16_384) {
        Ok(p) => p,
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
        {
            notes.push("kexinit=sent peer=(timeout)".into());
            match curve25519_ecdh_selfcheck() {
                Ok(s) => notes.push(s),
                Err(e) => notes.push(format!("ecdh_selfcheck=fail ({e})")),
            }
            notes.push("stop=host_key_sign Missing (no peer KEXINIT)".into());
            return (SshStage::HostKeySign, notes.join("; "));
        }
        Err(e) => {
            return (SshStage::KexInit, format!("kexinit=sent peer_err ({e})"));
        }
    };
    notes.push(format!(
        "kexinit=sent advertise_ed25519={advertise} peer_payload_len={}",
        peer_payload.len()
    ));

    let peer = match parse_peer_kexinit(&peer_payload) {
        Some(v) => v,
        None => {
            notes.push("algo_select=peer_kexinit_parse_fail".into());
            match curve25519_ecdh_selfcheck() {
                Ok(s) => notes.push(s),
                Err(e) => notes.push(format!("ecdh_selfcheck=fail ({e})")),
            }
            notes.push("stop=host_key_sign Missing".into());
            return (SshStage::HostKeySign, notes.join("; "));
        }
    };
    let hostkey_ok = if advertise {
        peer.hostkey.iter().any(|n| n == "ssh-ed25519")
    } else {
        peer.hostkey
            .iter()
            .any(|n| n == "arks-partial-missing-hostkey-sign")
    };
    let (selected_kex, enc_c2s, enc_s2c) = match negotiate_algorithms(&peer) {
        Ok(selected) => selected,
        Err(reason) => {
            notes.push(format!("stop=algo_select ({reason})"));
            return (SshStage::AlgoSelect, notes.join("; "));
        }
    };
    notes.push(format!(
        "algo_select=kex={} hostkey_common={hostkey_ok} c2s={} s2c={} peer_kex_n={} peer_hostkey_n={}",
        selected_kex.as_str(),
        enc_c2s.as_str(),
        enc_s2c.as_str(),
        peer.kex.len(),
        peer.hostkey.len()
    ));
    if advertise && !hostkey_ok {
        notes.push(
            "note: peer did not offer ssh-ed25519 — still attempt KEX; sign may be unused".into(),
        );
    }

    match curve25519_ecdh_selfcheck() {
        Ok(s) => notes.push(s),
        Err(e) => {
            notes.push(format!("ecdh_selfcheck=fail ({e})"));
            return (SshStage::Ecdh, notes.join("; "));
        }
    }

    let (stage, kex_notes) = try_peer_kex_and_sign(
        stream,
        &peer,
        selected_kex,
        enc_c2s,
        enc_s2c,
        host,
        our_id,
        peer_id,
        &our_kexinit,
        &peer_payload,
        authorized_keys,
        repo_path,
    );
    notes.push(kex_notes);

    // If KEX stopped before NEWKEYS, still record offline auth + pack dispatch notes.
    if !matches!(
        stage,
        SshStage::EncryptedTransport | SshStage::AuthPublickey | SshStage::ChannelSession
    ) {
        notes.push(publickey_verify_scaffold(authorized_keys, host));
        notes.push(channel_git_hookup_scaffold(repo_path));
    }
    notes.push(format!("reached_stage={}", stage.as_str()));
    (stage, notes.join("; "))
}

/// Run an in-process SSH listener (durable accept per SoT §17(c)).
///
/// Advances structured KEX / sign / NEWKEYS / auth / channel stages per
/// connection. Stays up until `stop` is set. Bind failure fail-closed.
///
/// Callers MUST NOT silent-degrade to HTTP-only when SSH was left enabled.
pub fn serve_ssh_listener(opts: ServeSshOptions, stop: Arc<AtomicBool>) -> Result<(), ServerError> {
    let listener = TcpListener::bind(opts.listen)?;
    listener.set_nonblocking(true)?;
    serve_ssh_on_listener(listener, opts, stop)
}

fn serve_ssh_on_listener(
    mut listener: TcpListener,
    opts: ServeSshOptions,
    stop: Arc<AtomicBool>,
) -> Result<(), ServerError> {
    let host_st = path_status(&opts.host_key);
    let auth_st = path_status(&opts.authorized_keys);
    let host_fmt = probe_host_key_format(&opts.host_key);
    let auth_probe = probe_authorized_keys(&opts.authorized_keys);
    let repo_st = if opts.path.exists() {
        "present"
    } else {
        "missing"
    };
    let host_key = match load_host_ed25519(&opts.host_key) {
        Ok(h) => Some(h),
        Err(e) => {
            // Keep going — Partial without sign when key missing/unloadable.
            let _ = e;
            None
        }
    };
    let host_load = if host_key.is_some() {
        "ed25519_unencrypted_ok"
    } else {
        "unloadable_or_absent"
    };

    let mut current = listener.local_addr().unwrap_or(opts.listen);
    let our_id = "SSH-2.0-arks";
    eprintln!(
        "arks serve SSH durable listen on {current}; \
         host_key={hk} ({host_st}; format={host_fmt}; load={host_load}); \
         authorized_keys={ak} ({auth_st}; {auth_probe}); path={path} ({repo_st})",
        hk = opts.host_key.display(),
        ak = opts.authorized_keys.display(),
        path = opts.path.display(),
    );

    let host_key = Arc::new(host_key);
    let auth_keys = opts.authorized_keys.clone();
    let repo_path = opts.path.clone();
    let host_load = Arc::new(host_load.to_string());
    let session_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    // Bounded dual-bind drain (mirror HTTP B7 Claimed; research:root/20261111090827).
    let mut draining: Vec<(TcpListener, SocketAddr, Instant)> = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        if let Some(slot) = &opts.rebind_desired {
            if let Ok(mut g) = slot.lock() {
                if let Some(new_addr) = g.take() {
                    if new_addr != current {
                        match TcpListener::bind(new_addr) {
                            Ok(l) => {
                                if let Err(e) = l.set_nonblocking(true) {
                                    eprintln!(
                                        "arks serve SSH: live rebind bind ok but \
                                         nonblocking fail ({e}); keeping {current}"
                                    );
                                    *g = Some(new_addr);
                                } else {
                                    eprintln!(
                                        "arks serve SSH: live rebind dual-bind {current} → {new_addr}; \
                                         prior listener draining for 5s"
                                    );
                                    let old = std::mem::replace(&mut listener, l);
                                    draining.push((
                                        old,
                                        current,
                                        Instant::now() + Duration::from_secs(5),
                                    ));
                                    current = new_addr;
                                }
                            }
                            Err(e) => {
                                eprintln!(
                                    "arks serve SSH: live rebind fail {current} → \
                                     {new_addr} ({e}); keeping prior listen"
                                );
                            }
                        }
                    }
                }
            }
        }
        draining.retain(|(_, old_addr, deadline)| {
            if Instant::now() < *deadline {
                true
            } else {
                eprintln!("arks serve SSH: rebind drain complete; closing {old_addr}");
                false
            }
        });

        let spawn_session = |stream: TcpStream, peer: SocketAddr| {
            let n = session_counter.fetch_add(1, Ordering::SeqCst) + 1;
            let host_key = Arc::clone(&host_key);
            let auth_keys = auth_keys.clone();
            let repo_path = repo_path.clone();
            let host_load = Arc::clone(&host_load);
            let our_id = our_id.to_string();
            thread::spawn(move || {
                handle_ssh_session(
                    stream,
                    peer,
                    n,
                    &our_id,
                    host_key.as_ref().as_ref(),
                    &auth_keys,
                    &repo_path,
                    host_load.as_str(),
                );
            });
        };

        match listener.accept() {
            Ok((stream, peer)) => spawn_session(stream, peer),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                return Err(ServerError::Msg(format!(
                    "arks serve SSH durable accept err on {current}: {e}"
                )));
            }
        }
        for (old_listener, _, _) in &draining {
            match old_listener.accept() {
                Ok((stream, peer)) => spawn_session(stream, peer),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => eprintln!("arks serve SSH: draining listener accept error: {e}"),
            }
        }
    }

    eprintln!(
        "arks serve SSH durable listen stopped on {current} \
         (sessions={}; ops SSHD + upload-pack/receive-pack still valid)",
        session_counter.load(Ordering::SeqCst)
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_ssh_session(
    mut stream: TcpStream,
    peer: SocketAddr,
    sessions: u64,
    our_id: &str,
    host_key: Option<&HostEd25519>,
    authorized_keys: &Path,
    path: &Path,
    host_load: &str,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    // Longer read window so held peers can overlap a dual-bind drain (IW-B7-SSH).
    let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(8)));
    let ours = format!("{our_id}\r\n");
    let _ = stream.write_all(ours.as_bytes());
    let _ = stream.flush();
    let peer_id = read_ssh_identification(&mut stream)
        .unwrap_or_default()
        .chars()
        .take(255)
        .collect::<String>();
    let id_part = if peer_id.is_empty() {
        format!("id_exchange=no_peer_id peer={peer} peer_id=(empty/timeout)")
    } else {
        format!("id_exchange=ok peer={peer} peer_id={peer_id}")
    };
    let (stage, kex_part) = if peer_id.is_empty() {
        match curve25519_ecdh_selfcheck() {
            Ok(s) => {
                let auth = publickey_verify_scaffold(authorized_keys, host_key);
                let chan = channel_git_hookup_scaffold(path);
                (
                    SshStage::HostKeySign,
                    format!(
                        "kex=skipped_no_peer_id; {s}; host_load={host_load}; {auth}; {chan}; \
                         stop=host_key_sign/wire Missing without peer"
                    ),
                )
            }
            Err(e) => (
                SshStage::Ecdh,
                format!("kex=skipped_no_peer_id; ecdh_selfcheck=fail ({e})"),
            ),
        }
    } else {
        run_kex_stages(
            &mut stream,
            host_key,
            our_id,
            &peer_id,
            authorized_keys,
            path,
        )
    };
    // Flush then half-close write so in-flight CHANNEL_DATA is not RST'd.
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
    eprintln!(
        "arks serve SSH session#{sessions} reached_stage={} \
         ({id_part}; {kex_part})",
        stage.as_str()
    );
}

type LoopbackSsh = (
    SocketAddr,
    Arc<AtomicBool>,
    thread::JoinHandle<Result<(), ServerError>>,
);

/// Spawn durable SSH listener on a background thread (cohost with HTTP/forge).
///
/// Binds the socket synchronously before spawning so bind failures surface
/// immediately and the kernel listen queue is ready before returning.
pub fn spawn_ssh_listener(
    opts: ServeSshOptions,
) -> Result<(Arc<AtomicBool>, ListenerThread), ServerError> {
    let listener = TcpListener::bind(opts.listen)?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let handle = thread::spawn(move || serve_ssh_on_listener(listener, opts, stop2));
    Ok((stop, handle))
}

/// Ephemeral loopback SSH listener for `arks serve ssh-smoke --git-pack` and tests.
///
/// Keeps the bound `TcpListener` alive and passes it directly into the serving
/// thread (no port-drop TOCTOU window or blind sleep).
pub fn spawn_loopback_ssh(opts: ServeSshOptions) -> Result<LoopbackSsh, ServerError> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let mut opts = opts;
    opts.listen = addr;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let handle = thread::spawn(move || serve_ssh_on_listener(listener, opts, stop2));
    Ok((addr, stop, handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    #[test]
    fn parse_git_exec_services() {
        assert_eq!(
            parse_git_exec_service("git-upload-pack '/tmp/r.git'"),
            Some("git-upload-pack")
        );
        assert_eq!(
            parse_git_exec_service("git-receive-pack '/tmp/r.git'"),
            Some("git-receive-pack")
        );
        assert_eq!(parse_git_exec_service("bash"), None);
    }

    #[test]
    fn chacha_aead_roundtrip_partial() {
        let shared = x25519_shared_as_mpint(&[7u8; 32]);
        let h = Sha256::digest(b"exchange-hash-partial");
        let note = encrypted_transport_selfcheck(&shared, &h);
        assert!(note.contains("selfcheck=ok"), "{note}");
    }

    #[test]
    fn rfc8731_shared_secret_mpint_encoding() {
        let mut high_bit = [0u8; 32];
        high_bit[0] = 0x80;
        let encoded = x25519_shared_as_mpint(&high_bit);
        assert_eq!(&encoded[..4], &33u32.to_be_bytes());
        assert_eq!(encoded[4], 0);
        assert_eq!(encoded[5], 0x80);

        let mut leading_zero = [0u8; 32];
        leading_zero[1] = 1;
        let encoded = x25519_shared_as_mpint(&leading_zero);
        assert_eq!(&encoded[..4], &31u32.to_be_bytes());
        assert_eq!(encoded[4], 1);
    }

    #[test]
    fn authorized_keys_verify_partial() {
        let dir = tempfile::tempdir().unwrap();
        let seed = [9u8; 32];
        let signing = SigningKey::from_bytes(&seed);
        let vk = signing.verifying_key();
        let blob = build_ssh_ed25519_public_blob(vk.as_bytes());
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &blob);
        let ak = dir.path().join("authorized_keys");
        std::fs::write(&ak, format!("ssh-ed25519 {b64} test@arks\n")).unwrap();
        let challenge = b"challenge-partial";
        let sig = signing.sign(challenge);
        let mut sig_blob = Vec::new();
        sig_blob.extend(ssh_string(b"ssh-ed25519"));
        sig_blob.extend(ssh_string(&sig.to_bytes()));
        verify_publickey_against_authorized(&ak, &blob, challenge, &sig_blob).unwrap();
    }

    #[test]
    fn ssh_receive_pack_rejects_archived_repo() {
        let dir = tempfile::tempdir().unwrap();
        let repo_path = dir.path().join("arch.git");
        std::fs::create_dir_all(repo_path.join("objects")).unwrap();
        std::fs::create_dir_all(repo_path.join("refs").join("heads")).unwrap();
        std::fs::write(repo_path.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            repo_path.join("config"),
            "[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
        )
        .unwrap();
        let mut store = crate::web_ui::store::ForgeStore::load(&repo_path);
        store.archived = true;
        store.save(&repo_path).unwrap();
        let err = dispatch_git_exec_to_pack(&repo_path, "git-receive-pack '.'").unwrap_err();
        assert!(
            err.contains("archived"),
            "SSH receive-pack must reject archived repo: {err}"
        );
    }

    #[test]
    fn ssh_identity_resolution_and_rbac_with_pusher_ssh_user() {
        let dir = tempfile::tempdir().unwrap();
        let alice_sk = SigningKey::from_bytes(&[1u8; 32]);
        let bob_sk = SigningKey::from_bytes(&[2u8; 32]);
        let carol_sk = SigningKey::from_bytes(&[3u8; 32]);

        let alice_blob = build_ssh_ed25519_public_blob(alice_sk.verifying_key().as_bytes());
        let bob_blob = build_ssh_ed25519_public_blob(bob_sk.verifying_key().as_bytes());
        let carol_blob = build_ssh_ed25519_public_blob(carol_sk.verifying_key().as_bytes());

        let alice_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &alice_blob);
        let bob_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bob_blob);
        let carol_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &carol_blob);

        let ak = dir.path().join("authorized_keys");
        std::fs::write(
            &ak,
            format!(
                "# alice (laptop)\nssh-ed25519 {alice_b64} alice@example.invalid\n\
                 # bob (reader-key)\nssh-ed25519 {bob_b64} bob@example.invalid\n\
                 # carol (collab-key)\nssh-ed25519 {carol_b64} carol@example.invalid\n"
            ),
        )
        .unwrap();

        let challenge = b"ssh-userauth-challenge";
        let alice_sig = sign_ssh_ed25519(
            &HostEd25519 {
                signing: alice_sk,
                public_blob: alice_blob.clone(),
            },
            challenge,
        );
        let comment_user =
            verify_publickey_against_authorized(&ak, &alice_blob, challenge, &alice_sig).unwrap();
        assert_eq!(comment_user.as_deref(), Some("alice"));

        let mut store = ForgeStore {
            visibility: "private".into(),
            ..Default::default()
        };
        store.users.push(crate::web_ui::store::UserAccount {
            username: "alice".into(),
            password_hash: "x".into(),
            role: "admin".into(),
            ssh_keys: vec![crate::web_ui::store::SshKeyRecord {
                title: "laptop".into(),
                public_key: format!("ssh-ed25519 {alice_b64} alice@example.invalid"),
                added_at: 1,
                fingerprint: String::new(),
            }],
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.users.push(crate::web_ui::store::UserAccount {
            username: "bob".into(),
            password_hash: "x".into(),
            role: "reader".into(),
            ssh_keys: vec![crate::web_ui::store::SshKeyRecord {
                title: "reader-key".into(),
                public_key: format!("ssh-ed25519 {bob_b64} bob@example.invalid"),
                added_at: 1,
                fingerprint: String::new(),
            }],
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.users.push(crate::web_ui::store::UserAccount {
            username: "carol".into(),
            password_hash: "x".into(),
            role: "reader".into(),
            ssh_keys: vec![crate::web_ui::store::SshKeyRecord {
                title: "collab-key".into(),
                public_key: format!("ssh-ed25519 {carol_b64} carol@example.invalid"),
                added_at: 1,
                fingerprint: String::new(),
            }],
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.collaborators.push("carol".into());

        // Connecting as `git@host` with alice's key resolves to `alice` and binds Pusher::ssh_user.
        let alice_id = SshAuthIdentity {
            request_user: "git".into(),
            key_comment_user: Some("alice".into()),
            public_blob: alice_blob,
        };
        let resolved_alice = resolve_ssh_identity(&store, &alice_id);
        assert_eq!(resolved_alice.as_deref(), Some("alice"));
        let pusher = Pusher::ssh_user(resolved_alice.as_deref().unwrap());
        assert_eq!(pusher.transport, "ssh");
        assert_eq!(pusher.verified_user.as_deref(), Some("alice"));
        assert!(check_ssh_repo_rbac(&store, resolved_alice.as_deref(), false).is_ok());
        assert!(check_ssh_repo_rbac(&store, resolved_alice.as_deref(), true).is_ok());

        // Spoofing `alice@host` with bob's key MUST resolve to `bob` (never `alice`) and fail RBAC.
        let spoof_id = SshAuthIdentity {
            request_user: "alice".into(),
            key_comment_user: Some("bob".into()),
            public_blob: bob_blob,
        };
        let resolved_bob = resolve_ssh_identity(&store, &spoof_id);
        assert_eq!(resolved_bob.as_deref(), Some("bob"));
        assert!(check_ssh_repo_rbac(&store, resolved_bob.as_deref(), false).is_err());
        assert!(check_ssh_repo_rbac(&store, resolved_bob.as_deref(), true).is_err());

        // Explicit `"reader"` collaborator (`carol`) passes private read (`upload-pack`)
        // but is denied push (`receive-pack`) to match HTTP parity.
        let carol_id = SshAuthIdentity {
            request_user: "git".into(),
            key_comment_user: Some("carol".into()),
            public_blob: carol_blob,
        };
        let resolved_carol = resolve_ssh_identity(&store, &carol_id);
        assert_eq!(resolved_carol.as_deref(), Some("carol"));
        assert!(check_ssh_repo_rbac(&store, resolved_carol.as_deref(), false).is_ok());
        assert!(check_ssh_repo_rbac(&store, resolved_carol.as_deref(), true).is_err());
    }

    #[test]
    fn ssh_channel_pipe_bidirectional_window_adjust_over_2mib() {
        let key_c2s = [0x11u8; 64];
        let key_s2c = [0x22u8; 64];
        let payload_len = (2 * 1024 * 1024) + (512 * 1024); // 2.5 MiB (> 2 MiB window)

        // Part 1: >2 MiB peer -> server transfer (push) must trigger WINDOW_ADJUST back to peer.
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let expected: Vec<u8> = (0..payload_len).map(|i| (i % 251) as u8).collect();
            let client_data = expected.clone();

            let client = thread::spawn(move || -> u64 {
                let mut sock = TcpStream::connect(addr).unwrap();
                sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                sock.set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut c2s = OpenSshChaCha::new(&key_c2s, 0).unwrap();
                let mut s2c = OpenSshChaCha::new(&key_s2c, 0).unwrap();
                let mut remote_window: u32 = SSH_LOCAL_INITIAL_WINDOW;
                let mut total_adjust_received: u64 = 0;

                for chunk in client_data.chunks(16_384) {
                    while (remote_window as usize) < chunk.len() {
                        let msg = read_encrypted_packet(&mut sock, &mut s2c, 65_536).unwrap();
                        assert_eq!(msg.first().copied(), Some(93), "expected WINDOW_ADJUST");
                        let mut off = 1usize;
                        let _chan = read_u32(&msg, &mut off).unwrap();
                        let add = read_u32(&msg, &mut off).unwrap();
                        remote_window = remote_window.saturating_add(add);
                        total_adjust_received += u64::from(add);
                    }
                    let mut pkt = vec![94]; // CHANNEL_DATA
                    pkt.extend_from_slice(&0u32.to_be_bytes());
                    pkt.extend(ssh_string(chunk));
                    write_encrypted_packet(&mut sock, &mut c2s, &pkt).unwrap();
                    remote_window -= chunk.len() as u32;
                }
                let mut eof = vec![96];
                eof.extend_from_slice(&0u32.to_be_bytes());
                write_encrypted_packet(&mut sock, &mut c2s, &eof).unwrap();
                let _ = sock.shutdown(std::net::Shutdown::Write);
                while let Ok(msg) = read_encrypted_packet(&mut sock, &mut s2c, 65_536) {
                    if msg.first().copied() == Some(93) {
                        let mut off = 1usize;
                        let _chan = read_u32(&msg, &mut off).unwrap();
                        let add = read_u32(&msg, &mut off).unwrap();
                        total_adjust_received += u64::from(add);
                    }
                }
                total_adjust_received
            });

            let (mut srv_sock, _) = listener.accept().unwrap();
            srv_sock
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            srv_sock
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let c2s = OpenSshChaCha::new(&key_c2s, 0).unwrap();
            let s2c = OpenSshChaCha::new(&key_s2c, 0).unwrap();
            let mut transport = SshTransport::for_test(&mut srv_sock, c2s, s2c);
            let mut pipe = SshChannelPipe {
                transport: &mut transport,
                peer_channel: 7,
                max_data: 16_384,
                local_window_remaining: SSH_LOCAL_INITIAL_WINDOW,
                local_window_consumed: 0,
                peer_window_remaining: 65_536,
                inbox: VecDeque::new(),
                eof: false,
                closed: false,
            };
            let mut received = Vec::with_capacity(payload_len);
            pipe.read_to_end(&mut received).unwrap();
            assert_eq!(received.len(), expected.len());
            assert_eq!(received, expected);
            let total_adjust = client.join().unwrap();
            assert!(
                total_adjust >= 512 * 1024,
                "server must send WINDOW_ADJUST during >2 MiB push (got {total_adjust})"
            );
        }

        // Part 2: >2 MiB server -> peer transfer (clone/fetch) with small 128 KiB peer initial
        // window must wait for peer WINDOW_ADJUST and preserve interleaved CHANNEL_DATA in inbox.
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let expected: Vec<u8> = (0..payload_len).map(|i| ((i * 7) % 251) as u8).collect();
            let initial_peer_window: u32 = 128 * 1024;

            let client = thread::spawn(move || -> Vec<u8> {
                let mut sock = TcpStream::connect(addr).unwrap();
                sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                sock.set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut c2s = OpenSshChaCha::new(&key_c2s, 0).unwrap();
                let mut s2c = OpenSshChaCha::new(&key_s2c, 0).unwrap();
                let mut got = Vec::with_capacity(payload_len);
                let mut remaining_window: u32 = initial_peer_window;
                let mut sent_interleaved_data = false;

                while got.len() < payload_len {
                    let msg = read_encrypted_packet(&mut sock, &mut s2c, 65_536).unwrap();
                    assert_eq!(msg.first().copied(), Some(94), "expected CHANNEL_DATA");
                    let mut off = 1usize;
                    let _chan = read_u32(&msg, &mut off).unwrap();
                    let data = read_ssh_bytes(&msg, &mut off).unwrap();
                    assert!(
                        (data.len() as u32) <= remaining_window,
                        "server violated peer RFC 4254 window: sent {} with {} remaining",
                        data.len(),
                        remaining_window
                    );
                    remaining_window -= data.len() as u32;
                    got.extend_from_slice(&data);

                    if remaining_window == 0 && got.len() < payload_len {
                        if !sent_interleaved_data {
                            let mut inter = vec![94]; // interleaved CHANNEL_DATA while server blocks
                            inter.extend_from_slice(&0u32.to_be_bytes());
                            inter.extend(ssh_string(b"interleaved-ping"));
                            write_encrypted_packet(&mut sock, &mut c2s, &inter).unwrap();
                            sent_interleaved_data = true;
                        }
                        let refill: u32 = 256 * 1024;
                        let mut adj = vec![93]; // WINDOW_ADJUST
                        adj.extend_from_slice(&0u32.to_be_bytes());
                        adj.extend_from_slice(&refill.to_be_bytes());
                        write_encrypted_packet(&mut sock, &mut c2s, &adj).unwrap();
                        remaining_window += refill;
                    }
                }
                got
            });

            let (mut srv_sock, _) = listener.accept().unwrap();
            srv_sock
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            srv_sock
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let c2s = OpenSshChaCha::new(&key_c2s, 0).unwrap();
            let s2c = OpenSshChaCha::new(&key_s2c, 0).unwrap();
            let mut transport = SshTransport::for_test(&mut srv_sock, c2s, s2c);
            let mut pipe = SshChannelPipe {
                transport: &mut transport,
                peer_channel: 7,
                max_data: 16_384,
                local_window_remaining: SSH_LOCAL_INITIAL_WINDOW,
                local_window_consumed: 0,
                peer_window_remaining: initial_peer_window,
                inbox: VecDeque::new(),
                eof: false,
                closed: false,
            };
            pipe.write_all(&expected).unwrap();
            pipe.flush().unwrap();

            let mut buffered = [0u8; 32];
            let n = pipe.read(&mut buffered).unwrap();
            assert_eq!(&buffered[..n], b"interleaved-ping");

            let client_got = client.join().unwrap();
            assert_eq!(client_got.len(), expected.len());
            assert_eq!(client_got, expected);
        }
    }

    #[test]
    fn open_ssh_repo_multi_repo_hardening() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repos");
        let outside = dir.path().join("secret.git");
        std::fs::create_dir_all(&root).unwrap();

        for repo_dir in [
            root.join("alpha.git"),
            root.join("beta"),
            root.join("gamma").join(".git"),
            outside.clone(),
        ] {
            std::fs::create_dir_all(repo_dir.join("objects")).unwrap();
            std::fs::create_dir_all(repo_dir.join("refs/heads")).unwrap();
            std::fs::write(repo_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        }

        assert!(open_ssh_repo(&root, "git-upload-pack '/alpha.git'").is_ok());
        assert!(open_ssh_repo(&root, "git-upload-pack '/alpha'").is_ok());
        assert!(open_ssh_repo(&root, "git-upload-pack '/beta'").is_ok());
        assert!(open_ssh_repo(&root, "git-upload-pack '/gamma'").is_ok());

        for bad in [
            "git-upload-pack '/../secret.git'",
            "git-upload-pack '/alpha/../../secret.git'",
            "git-upload-pack '/alpha\0.git'",
            "git-upload-pack '/.arks-server'",
            "git-upload-pack '/.arks-server/auth'",
            "git-upload-pack '/.arks-global-auth'",
            "git-upload-pack '/.git'",
            "git-upload-pack '/..\\secret.git'",
            "git-upload-pack '.'",
        ] {
            assert!(
                open_ssh_repo(&root, bad).is_err(),
                "must reject traversal/invalid ssh path: {bad}"
            );
        }

        #[cfg(unix)]
        {
            let link = root.join("escape.git");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(
                open_ssh_repo(&root, "git-upload-pack '/escape.git'").is_err(),
                "must reject symlink escaping multi-repo root"
            );
        }
    }

    #[test]
    fn ssh_rbac_corrupt_store_fails_closed() {
        let corrupt_store = ForgeStore {
            corrupt: true,
            ..Default::default()
        };
        let auth = SshAuthIdentity {
            request_user: "alice".into(),
            key_comment_user: Some("alice".into()),
            public_blob: Vec::new(),
        };
        assert_eq!(resolve_ssh_identity(&corrupt_store, &auth), None);
        let read_err = check_ssh_repo_rbac(&corrupt_store, Some("alice"), false).unwrap_err();
        assert!(read_err.contains("corrupted"), "{read_err}");
        let write_err = check_ssh_repo_rbac(&corrupt_store, Some("alice"), true).unwrap_err();
        assert!(write_err.contains("corrupted"), "{write_err}");
    }

    #[test]
    fn ssh_identity_rejects_keyless_admin_request_user_spoofing() {
        let attacker_sk = SigningKey::from_bytes(&[42u8; 32]);
        let attacker_blob = build_ssh_ed25519_public_blob(attacker_sk.verifying_key().as_bytes());

        let mut store = ForgeStore {
            visibility: "private".into(),
            ..Default::default()
        };
        // Keyless admin account (`ssh_keys` is empty).
        store.users.push(crate::web_ui::store::UserAccount {
            username: "admin".into(),
            password_hash: "x".into(),
            role: "admin".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });

        // Unannotated key claiming `request_user: "admin"` MUST NOT bind to keyless admin.
        let spoof = SshAuthIdentity {
            request_user: "admin".into(),
            key_comment_user: None,
            public_blob: attacker_blob.clone(),
        };
        assert_eq!(resolve_ssh_identity(&store, &spoof), None);
        assert!(check_ssh_repo_rbac(&store, None, false).is_err());
        assert!(check_ssh_repo_rbac(&store, None, true).is_err());

        // Explicit `# admin (ops)` annotation in `authorized_keys` remains trusted.
        let annotated = SshAuthIdentity {
            request_user: "git".into(),
            key_comment_user: Some("admin".into()),
            public_blob: attacker_blob,
        };
        assert_eq!(
            resolve_ssh_identity(&store, &annotated).as_deref(),
            Some("admin")
        );
        assert!(check_ssh_repo_rbac(&store, Some("admin"), true).is_ok());
    }

    #[test]
    fn ssh_reader_collaborator_upload_allowed_receive_denied_and_multi_repo_global_auth_syncs() {
        let mut store = ForgeStore {
            visibility: "private".into(),
            ..Default::default()
        };
        store.users.push(crate::web_ui::store::UserAccount {
            username: "reader_collab".into(),
            password_hash: "x".into(),
            role: "reader".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.users.push(crate::web_ui::store::UserAccount {
            username: "maint1".into(),
            password_hash: "x".into(),
            role: "maintainer".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.collaborators.push("reader_collab".into());

        // Reader collaborator can upload-pack (read) but is denied receive-pack (push).
        assert!(check_ssh_repo_rbac(&store, Some("reader_collab"), false).is_ok());
        let err = check_ssh_repo_rbac(&store, Some("reader_collab"), true).unwrap_err();
        assert!(err.contains("cannot push"), "{err}");

        // Maintainer passes both upload-pack and receive-pack.
        assert!(check_ssh_repo_rbac(&store, Some("maint1"), false).is_ok());
        assert!(check_ssh_repo_rbac(&store, Some("maint1"), true).is_ok());

        // Multi-repo root global auth sync populates child repo ForgeStore before RBAC.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("multi");
        let child = root.join("demo.git");
        let global = crate::web_ui::multi_repo_auth_dir(&root);
        std::fs::create_dir_all(child.join("objects")).unwrap();
        std::fs::create_dir_all(child.join("refs/heads")).unwrap();
        std::fs::write(child.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(&global).unwrap();

        let admin_sk = SigningKey::from_bytes(&[77u8; 32]);
        let admin_blob = build_ssh_ed25519_public_blob(admin_sk.verifying_key().as_bytes());
        let admin_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &admin_blob);
        let mut gstore = ForgeStore::load(&global);
        gstore.users.push(crate::web_ui::store::UserAccount {
            username: "global_admin".into(),
            password_hash: "x".into(),
            role: "admin".into(),
            ssh_keys: vec![crate::web_ui::store::SshKeyRecord {
                title: "deploy".into(),
                public_key: format!("ssh-ed25519 {admin_b64} global-admin@example.invalid"),
                added_at: 1,
                fingerprint: String::new(),
            }],
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        gstore.save(&global).unwrap();

        let repo = open_ssh_repo(&root, "git-receive-pack '/demo.git'").unwrap();
        assert_ne!(repo.common_dir(), root.as_path());
        crate::web_ui::sync_global_auth_into_repo(&root, repo.common_dir());
        let synced = ForgeStore::load_shared(repo.common_dir());
        let id = SshAuthIdentity {
            request_user: "git".into(),
            key_comment_user: None,
            public_blob: admin_blob,
        };
        let resolved = resolve_ssh_identity(&synced, &id);
        assert_eq!(resolved.as_deref(), Some("global_admin"));
        assert!(check_ssh_repo_rbac(&synced, resolved.as_deref(), true).is_ok());
    }

    #[test]
    fn is_wrong_kex_guess_checks_server_first_offered_kex_per_rfc4253() {
        let make_peer = |kex: &[&str], hostkey: &[&str]| PeerKexInit {
            kex: kex.iter().map(|s| (*s).to_string()).collect(),
            hostkey: hostkey.iter().map(|s| (*s).to_string()).collect(),
            enc_c2s: vec![crate::ssh_pq_crypto::CIPHER_CHACHA20_POLY1305_OPENSSH.into()],
            enc_s2c: vec![crate::ssh_pq_crypto::CIPHER_CHACHA20_POLY1305_OPENSSH.into()],
            mac_c2s: Vec::new(),
            mac_s2c: Vec::new(),
            first_kex_packet_follows: true,
        };

        // Matches server's first KEX (`mlkem768x25519-sha256`) and first hostkey -> right guess.
        assert!(!is_wrong_kex_guess(
            &make_peer(
                &[KEX_MLKEM768X25519_SHA256, "curve25519-sha256"],
                &["ssh-ed25519"]
            ),
            "ssh-ed25519"
        ));
        // Even if curve25519-sha256 would be selected, peer.kex[0] != server.kex[0] -> WRONG guess!
        assert!(is_wrong_kex_guess(
            &make_peer(&["curve25519-sha256"], &["ssh-ed25519"]),
            "ssh-ed25519"
        ));
        // Wrong first hostkey -> WRONG guess.
        assert!(is_wrong_kex_guess(
            &make_peer(
                &[KEX_MLKEM768X25519_SHA256],
                &["rsa-sha2-512", "ssh-ed25519"]
            ),
            "ssh-ed25519"
        ));
    }

    #[test]
    fn publickey_query_rejects_cert_algorithm_header_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let user_sk = SigningKey::from_bytes(&[0x81u8; 32]);
        let ca_sk = SigningKey::from_bytes(&[0x82u8; 32]);
        let ca_blob = build_ssh_ed25519_public_blob(ca_sk.verifying_key().as_bytes());
        let ca_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &ca_blob);
        let ak = dir.path().join("authorized_keys");
        std::fs::write(&ak, format!("@cert-authority * ssh-ed25519 {ca_b64} ca\n")).unwrap();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let cert = crate::ssh_pq_crypto::build_test_ed25519_user_cert(
            user_sk.verifying_key().as_bytes(),
            &ca_sk,
            7,
            "alice@ca",
            &["alice"],
            now.saturating_sub(60),
            now + 3600,
            &[],
            &[],
        );

        assert!(is_publickey_or_cert_authorized(
            &ak,
            crate::ssh_pq_crypto::CERT_ED25519_V01_OPENSSH,
            &cert,
            "alice"
        ));
        assert!(!is_publickey_or_cert_authorized(
            &ak,
            crate::ssh_pq_crypto::CERT_ECDSA_P256_V01_OPENSSH,
            &cert,
            "alice"
        ));
    }

    #[test]
    fn sanitize_lfs_repo_arg_hardens_single_and_multi_repo_modes() {
        // Single-repo omits path segment for `.` / empty / `/`.
        assert_eq!(sanitize_lfs_repo_arg(".", true).unwrap(), None);
        assert_eq!(sanitize_lfs_repo_arg("", true).unwrap(), None);
        assert_eq!(sanitize_lfs_repo_arg("/", true).unwrap(), None);
        assert_eq!(
            sanitize_lfs_repo_arg("/demo.git", true).unwrap().as_deref(),
            Some("demo.git")
        );

        // Multi-repo rejects empty or `.`.
        assert!(sanitize_lfs_repo_arg(".", false).is_err());
        assert!(sanitize_lfs_repo_arg("", false).is_err());
        assert_eq!(
            sanitize_lfs_repo_arg("/org/demo.git", false)
                .unwrap()
                .as_deref(),
            Some("org/demo.git")
        );

        // Both single-repo and multi-repo reject traversal, query, fragment, backslash, whitespace, control chars.
        for bad in [
            "../secret.git",
            "repo/../secret",
            "repo\\evil",
            "repo?foo=bar",
            "repo#frag",
            "repo name",
            "repo\tname",
            "repo\r\n",
            "repo\0x",
            ".hidden.git",
            "org/.hidden",
            "a//b",
        ] {
            assert!(
                sanitize_lfs_repo_arg(bad, true).is_err(),
                "single-repo must reject {bad:?}"
            );
            assert!(
                sanitize_lfs_repo_arg(bad, false).is_err(),
                "multi-repo must reject {bad:?}"
            );
        }
    }

    #[test]
    fn ssh_channel_pipe_caps_inbox_at_4mib_and_handles_disconnect() {
        let key_c2s = [0x31u8; 64];
        let key_s2c = [0x41u8; 64];

        // Part 1: Peer sends SSH_MSG_DISCONNECT (1) -> clean EOF on read and BrokenPipe on write.
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let client = thread::spawn(move || {
                let mut sock = TcpStream::connect(addr).unwrap();
                let mut c2s = OpenSshChaCha::new(&key_c2s, 0).unwrap();
                let mut disc = vec![1]; // SSH_MSG_DISCONNECT
                disc.extend_from_slice(&11u32.to_be_bytes()); // BY_APPLICATION
                disc.extend(ssh_string(b"bye"));
                disc.extend(ssh_string(b""));
                write_encrypted_packet(&mut sock, &mut c2s, &disc).unwrap();
            });
            let (mut srv_sock, _) = listener.accept().unwrap();
            srv_sock
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let c2s = OpenSshChaCha::new(&key_c2s, 0).unwrap();
            let s2c = OpenSshChaCha::new(&key_s2c, 0).unwrap();
            let mut transport = SshTransport::for_test(&mut srv_sock, c2s, s2c);
            let mut pipe = SshChannelPipe {
                transport: &mut transport,
                peer_channel: 1,
                max_data: 16_384,
                local_window_remaining: SSH_LOCAL_INITIAL_WINDOW,
                local_window_consumed: 0,
                peer_window_remaining: 65_536,
                inbox: VecDeque::new(),
                eof: false,
                closed: false,
            };
            let mut buf = [0u8; 16];
            assert_eq!(pipe.read(&mut buf).unwrap(), 0);
            assert!(pipe.eof);
            assert!(pipe.closed);
            let werr = pipe.write(b"after-disconnect").unwrap_err();
            assert_eq!(werr.kind(), std::io::ErrorKind::BrokenPipe);
            client.join().unwrap();
        }

        // Part 2: Rogue peer floods >4 MiB while peer send window is 0 -> returns InvalidData cleanly.
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let client = thread::spawn(move || {
                let mut sock = TcpStream::connect(addr).unwrap();
                let _ = sock.set_write_timeout(Some(Duration::from_secs(5)));
                let mut c2s = OpenSshChaCha::new(&key_c2s, 0).unwrap();
                let chunk = vec![0xabu8; 32_768];
                // Attempt to flood >4 MiB (130 * 32 KiB = 4.16 MiB) without sending WINDOW_ADJUST.
                for _ in 0..130 {
                    let mut pkt = vec![94]; // CHANNEL_DATA
                    pkt.extend_from_slice(&0u32.to_be_bytes());
                    pkt.extend(ssh_string(&chunk));
                    if write_encrypted_packet(&mut sock, &mut c2s, &pkt).is_err() {
                        break;
                    }
                }
            });
            let (mut srv_sock, _) = listener.accept().unwrap();
            srv_sock
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let c2s = OpenSshChaCha::new(&key_c2s, 0).unwrap();
            let s2c = OpenSshChaCha::new(&key_s2c, 0).unwrap();
            let mut transport = SshTransport::for_test(&mut srv_sock, c2s, s2c);
            let mut pipe = SshChannelPipe {
                transport: &mut transport,
                peer_channel: 2,
                max_data: 16_384,
                local_window_remaining: SSH_LOCAL_INITIAL_WINDOW,
                local_window_consumed: 0,
                peer_window_remaining: 0, // blocked waiting for peer WINDOW_ADJUST
                inbox: VecDeque::new(),
                eof: false,
                closed: false,
            };
            let err = pipe.write(b"blocked-write").unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            assert!(
                err.to_string().contains("inbox exceeded"),
                "unexpected err: {err}"
            );
            drop(pipe);
            let _ = client.join();
        }
    }
}
