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

mod auth;
mod channel;
#[cfg(test)]
mod tests;
mod transport;

use crate::error::ServerError;
use crate::serve::ListenRebindSlot;
use crate::ssh_pq_crypto::{
    CIPHER_AES256_GCM_OPENSSH, KEX_MLKEM768X25519_SHA256, rekey_bytes_override,
};
use auth::publickey_verify_scaffold;
use channel::channel_git_hookup_scaffold;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use transport::run_kex_stages;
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
