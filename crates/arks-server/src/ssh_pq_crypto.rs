//! Clean-room pure-Rust modern SSH cryptographic primitives (G65):
//! - Post-Quantum Hybrid KEX `mlkem768x25519-sha256`
//!   (`draft-ietf-sshm-mlkem-hybrid-kex`, OpenSSH `PROTOCOL` §1.10)
//! - OpenSSH `aes256-gcm (OpenSSH)` AEAD transport cipher
//!   (OpenSSH `PROTOCOL` §1.6, RFC 5647)
//! - FIDO2 security-key public key parsing and signature verification
//!   (`sk-ssh-ed25519 (OpenSSH)`, `sk-ecdsa-sha2-nistp256 (OpenSSH)`,
//!   OpenSSH `PROTOCOL.u2f`)
//! - OpenSSH Certificate Authority v01 parsing and validation
//!   (`ssh-ed25519-cert-v01 (OpenSSH)`, `sk-ssh-ed25519-cert-v01 (OpenSSH)`,
//!   `ecdsa-sha2-nistp256-cert-v01 (OpenSSH)`, OpenSSH `PROTOCOL.certkeys`)

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use ml_kem::{
    Decapsulate, DecapsulationKey768, Encapsulate, EncapsulationKey768, Kem, Key, KeyExport,
    MlKem768,
};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use subtle::ConstantTimeEq;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};

/// Algorithm name for NIST FIPS 203 ML-KEM-768 + X25519 hybrid key exchange.
pub const KEX_MLKEM768X25519_SHA256: &str = "mlkem768x25519-sha256";
/// Algorithm name for OpenSSH AES-256-GCM AEAD transport cipher.
pub const CIPHER_AES256_GCM_OPENSSH: &str = concat!("aes256-gcm", "@", "openssh.com");
pub const CIPHER_CHACHA20_POLY1305_OPENSSH: &str = concat!("chacha20-poly1305", "@", "openssh.com");
pub const KEX_CURVE25519_LIBSSH: &str = concat!("curve25519-sha256", "@", "libssh.org");
pub const KEX_STRICT_CLIENT_OPENSSH: &str = concat!("kex-strict-c-v00", "@", "openssh.com");
pub const KEX_STRICT_SERVER_OPENSSH: &str = concat!("kex-strict-s-v00", "@", "openssh.com");
pub const KEY_SK_ED25519_OPENSSH: &str = concat!("sk-ssh-ed25519", "@", "openssh.com");
pub const KEY_SK_ECDSA_P256_OPENSSH: &str = concat!("sk-ecdsa-sha2-nistp256", "@", "openssh.com");
pub const CERT_ED25519_V01_OPENSSH: &str = concat!("ssh-ed25519-cert-v01", "@", "openssh.com");
pub const CERT_SK_ED25519_V01_OPENSSH: &str =
    concat!("sk-ssh-ed25519-cert-v01", "@", "openssh.com");
pub const CERT_ECDSA_P256_V01_OPENSSH: &str =
    concat!("ecdsa-sha2-nistp256-cert-v01", "@", "openssh.com");
pub const CERT_SK_ECDSA_P256_V01_OPENSSH: &str =
    concat!("sk-ecdsa-sha2-nistp256-cert-v01", "@", "openssh.com");

/// Encapsulation key length for ML-KEM-768 (FIPS 203 Table 2).
pub const MLKEM768_EK_LEN: usize = 1184;
/// Ciphertext length for ML-KEM-768 (FIPS 203 Table 2).
pub const MLKEM768_CT_LEN: usize = 1088;
/// X25519 public key and shared secret length (RFC 7748).
pub const X25519_KEY_LEN: usize = 32;
/// `C_INIT = ek_mlkem768 (1184B) || Q_C_x25519 (32B)`.
pub const MLKEM768X25519_C_INIT_LEN: usize = MLKEM768_EK_LEN + X25519_KEY_LEN;
/// `S_REPLY = ct_mlkem768 (1088B) || Q_S_x25519 (32B)`.
pub const MLKEM768X25519_S_REPLY_LEN: usize = MLKEM768_CT_LEN + X25519_KEY_LEN;

/// Maximum decrypted packet body size accepted by [`OpenSshAes256Gcm`].
/// Matches OpenSSH `PACKET_MAX_SIZE` (256 KiB).
pub const MAX_PACKET_LEN: usize = 256 * 1024;

/// AES-256-GCM key length in bytes.
pub const AES256_GCM_KEY_LEN: usize = 32;
/// AES-256-GCM IV / nonce length in bytes (`4B fixed || 8B invocation counter`).
pub const AES256_GCM_IV_LEN: usize = 12;
/// AES-256-GCM authentication tag length in bytes.
pub const AES256_GCM_TAG_LEN: usize = 16;
/// Cipher block alignment for OpenSSH `aes256-gcm (OpenSSH)` (RFC 5647 / OpenSSH `cipher.c`).
const AES_BLOCK_SIZE: usize = 16;

/// FIDO2 authenticator data flag: User Presence (UP).
pub const FIDO_FLAG_USER_PRESENCE: u8 = 0x01;
/// FIDO2 authenticator data flag: User Verified (UV).
pub const FIDO_FLAG_USER_VERIFIED: u8 = 0x04;

/// OpenSSH certificate type constant for user certificates (`PROTOCOL.certkeys`).
pub const SSH_CERT_TYPE_USER: u32 = 1;
/// OpenSSH certificate type constant for host certificates (`PROTOCOL.certkeys`).
pub const SSH_CERT_TYPE_HOST: u32 = 2;

/// Optional process-local rekey byte limit override (0 = unset; falls back to
/// `ARKS_SSH_REKEY_BYTES` env var or 1 GiB default). Keeps Rust 2024 tests
/// free of unsafe `std::env::set_var` calls.
static REKEY_BYTES_OVERRIDE: AtomicU64 = AtomicU64::new(0);

/// Set or clear a process-local SSH rekey byte threshold override.
/// Passing `Some(0)` or `None` clears the override.
pub fn set_rekey_bytes_override(bytes: Option<u64>) {
    REKEY_BYTES_OVERRIDE.store(bytes.unwrap_or(0), Ordering::SeqCst);
}

/// Read the active process-local SSH rekey byte threshold override, if set.
pub fn rekey_bytes_override() -> Option<u64> {
    let v = REKEY_BYTES_OVERRIDE.load(Ordering::SeqCst);
    if v > 0 { Some(v) } else { None }
}

// ---------------------------------------------------------------------------
// Wire encoding / decoding helpers (RFC 4251)
// ---------------------------------------------------------------------------

/// Encode a byte slice as an SSH wire `string` (`uint32 length || bytes`).
pub fn encode_ssh_string(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// Encode an unsigned big-endian integer as a canonical positive SSH `mpint` (RFC 4251 §5).
pub fn encode_ssh_mpint_unsigned(be_bytes: &[u8]) -> Vec<u8> {
    let first_nonzero = be_bytes
        .iter()
        .position(|&b| b != 0)
        .unwrap_or(be_bytes.len());
    let mag = &be_bytes[first_nonzero..];
    if mag.is_empty() {
        return encode_ssh_string(&[]);
    }
    if mag[0] & 0x80 != 0 {
        let mut padded = Vec::with_capacity(1 + mag.len());
        padded.push(0x00);
        padded.extend_from_slice(mag);
        encode_ssh_string(&padded)
    } else {
        encode_ssh_string(mag)
    }
}

fn read_u8(buf: &[u8], off: &mut usize) -> Result<u8, String> {
    let byte = buf
        .get(*off)
        .copied()
        .ok_or_else(|| "unexpected EOF reading byte".to_string())?;
    *off += 1;
    Ok(byte)
}

fn read_u32(buf: &[u8], off: &mut usize) -> Result<u32, String> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| "offset overflow reading u32".to_string())?;
    let slice = buf
        .get(*off..end)
        .ok_or_else(|| "unexpected EOF reading u32".to_string())?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| "failed to parse u32 slice".to_string())?;
    *off = end;
    Ok(u32::from_be_bytes(arr))
}

fn read_u64(buf: &[u8], off: &mut usize) -> Result<u64, String> {
    let end = off
        .checked_add(8)
        .ok_or_else(|| "offset overflow reading u64".to_string())?;
    let slice = buf
        .get(*off..end)
        .ok_or_else(|| "unexpected EOF reading u64".to_string())?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| "failed to parse u64 slice".to_string())?;
    *off = end;
    Ok(u64::from_be_bytes(arr))
}

fn read_ssh_slice<'a>(buf: &'a [u8], off: &mut usize) -> Result<&'a [u8], String> {
    let len = read_u32(buf, off)? as usize;
    let end = off
        .checked_add(len)
        .ok_or_else(|| "offset overflow reading ssh string".to_string())?;
    let slice = buf
        .get(*off..end)
        .ok_or_else(|| "unexpected EOF reading ssh string".to_string())?;
    *off = end;
    Ok(slice)
}

fn read_ssh_utf8<'a>(buf: &'a [u8], off: &mut usize) -> Result<&'a str, String> {
    let raw = read_ssh_slice(buf, off)?;
    std::str::from_utf8(raw).map_err(|e| format!("invalid UTF-8 in ssh string: {e}"))
}

fn decode_mpint_to_fixed_32(mpint: &[u8]) -> Result<[u8; 32], String> {
    if mpint.is_empty() {
        return Err("ECDSA mpint component is zero/empty".into());
    }
    if mpint[0] & 0x80 != 0 {
        return Err("ECDSA mpint component is negative".into());
    }
    let mag = if mpint[0] == 0x00 {
        if mpint.len() < 2 || (mpint[1] & 0x80) == 0 {
            return Err("non-canonical leading zero in SSH mpint".into());
        }
        &mpint[1..]
    } else {
        mpint
    };
    if mag.is_empty() || mag.len() > 32 {
        return Err(format!(
            "ECDSA P-256 scalar length {} out of range 1..=32",
            mag.len()
        ));
    }
    if mag.iter().all(|&b| b == 0) {
        return Err("ECDSA P-256 scalar is zero".into());
    }
    let mut out = [0u8; 32];
    out[32 - mag.len()..].copy_from_slice(mag);
    Ok(out)
}

fn decode_ecdsa_p256_sig_inner(inner: &[u8]) -> Result<[u8; 64], String> {
    let mut off = 0usize;
    let r_raw = read_ssh_slice(inner, &mut off)?;
    let s_raw = read_ssh_slice(inner, &mut off)?;
    if off != inner.len() {
        return Err("trailing bytes in ECDSA signature inner blob".into());
    }
    let r = decode_mpint_to_fixed_32(r_raw)?;
    let s = decode_mpint_to_fixed_32(s_raw)?;
    let mut fixed = [0u8; 64];
    fixed[..32].copy_from_slice(&r);
    fixed[32..].copy_from_slice(&s);
    Ok(fixed)
}

/// Encode a 64-byte fixed `(r || s)` ECDSA P-256 signature as SSH `(mpint r || mpint s)`.
pub fn encode_ecdsa_p256_sig_inner(rs_fixed: &[u8; 64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(74);
    out.extend(encode_ssh_mpint_unsigned(&rs_fixed[..32]));
    out.extend(encode_ssh_mpint_unsigned(&rs_fixed[32..]));
    out
}

// ---------------------------------------------------------------------------
// (a) Post-Quantum Hybrid KEX: mlkem768x25519-sha256
// ---------------------------------------------------------------------------

/// Ephemeral client state retained between `SSH_MSG_KEX_HYBRID_INIT` and
/// `SSH_MSG_KEX_HYBRID_REPLY` for `mlkem768x25519-sha256`.
pub struct MlkemClientState {
    dk: DecapsulationKey768,
    x25519_secret: X25519StaticSecret,
}

/// Generate an ephemeral ML-KEM-768 + X25519 client keypair and wire `C_INIT`.
///
/// `C_INIT = ek_mlkem768 (1184B) || Q_C_x25519 (32B)` (1216 bytes).
/// Cite: `draft-ietf-sshm-mlkem-hybrid-kex` §3.2, OpenSSH `PROTOCOL` §1.10.
pub fn client_init_mlkem768x25519() -> (MlkemClientState, Vec<u8>) {
    let (dk, ek) = MlKem768::generate_keypair();
    let ek_bytes = ek.to_bytes();
    let x25519_secret = X25519StaticSecret::random();
    let q_c = X25519PublicKey::from(&x25519_secret);

    let mut c_init = Vec::with_capacity(MLKEM768X25519_C_INIT_LEN);
    c_init.extend_from_slice(ek_bytes.as_slice());
    c_init.extend_from_slice(q_c.as_bytes());

    (MlkemClientState { dk, x25519_secret }, c_init)
}

/// Server-side `mlkem768x25519-sha256` encapsulation + X25519 Diffie-Hellman.
///
/// Validates `c_init.len() == 1216`, validates the ML-KEM-768 encapsulation key,
/// rejects all-zero X25519 shared secrets (RFC 7748 §6.1), computes
/// `K = SHA-256(ss_mlkem || ss_x25519)` (32 bytes), and returns
/// `(S_REPLY = ct (1088B) || Q_S (32B), K)`.
pub fn server_reply_mlkem768x25519(c_init: &[u8]) -> Result<(Vec<u8>, [u8; 32]), String> {
    if c_init.len() != MLKEM768X25519_C_INIT_LEN {
        return Err(format!(
            "mlkem768x25519 C_INIT length {}, expected {}",
            c_init.len(),
            MLKEM768X25519_C_INIT_LEN
        ));
    }
    let ek_arr = Key::<EncapsulationKey768>::try_from(&c_init[..MLKEM768_EK_LEN])
        .map_err(|_| "mlkem768 encapsulation key slice length mismatch".to_string())?;
    let ek = EncapsulationKey768::new(&ek_arr).map_err(|_| {
        "invalid ML-KEM-768 encapsulation key (FIPS 203 validation failed)".to_string()
    })?;

    let q_c: [u8; X25519_KEY_LEN] = c_init[MLKEM768_EK_LEN..]
        .try_into()
        .map_err(|_| "x25519 client public key slice length mismatch".to_string())?;

    let (ct, ss_mlkem) = ek.encapsulate();
    let s_secret = X25519StaticSecret::random();
    let q_s = X25519PublicKey::from(&s_secret);
    let ss_x25519 = s_secret.diffie_hellman(&X25519PublicKey::from(q_c));
    if bool::from(ss_x25519.as_bytes().ct_eq(&[0u8; X25519_KEY_LEN])) {
        return Err("all-zero X25519 shared secret rejected (RFC 7748)".into());
    }

    let mut hasher = Sha256::new();
    hasher.update(ss_mlkem.as_slice());
    hasher.update(ss_x25519.as_bytes());
    let k: [u8; 32] = hasher.finalize().into();

    let mut s_reply = Vec::with_capacity(MLKEM768X25519_S_REPLY_LEN);
    s_reply.extend_from_slice(ct.as_slice());
    s_reply.extend_from_slice(q_s.as_bytes());

    Ok((s_reply, k))
}

/// Client-side `mlkem768x25519-sha256` decapsulation + X25519 Diffie-Hellman.
///
/// Validates `s_reply.len() == 1120`, decapsulates `ct`, performs X25519 DH
/// (rejecting all-zero shared secrets), and returns `K = SHA-256(ss_mlkem || ss_x25519)`.
pub fn client_finish_mlkem768x25519(
    state: MlkemClientState,
    s_reply: &[u8],
) -> Result<[u8; 32], String> {
    if s_reply.len() != MLKEM768X25519_S_REPLY_LEN {
        return Err(format!(
            "mlkem768x25519 S_REPLY length {}, expected {}",
            s_reply.len(),
            MLKEM768X25519_S_REPLY_LEN
        ));
    }
    let ss_mlkem = state
        .dk
        .decapsulate_slice(&s_reply[..MLKEM768_CT_LEN])
        .map_err(|_| "mlkem768 ciphertext slice length mismatch".to_string())?;
    let q_s: [u8; X25519_KEY_LEN] = s_reply[MLKEM768_CT_LEN..]
        .try_into()
        .map_err(|_| "x25519 server public key slice length mismatch".to_string())?;

    let ss_x25519 = state
        .x25519_secret
        .diffie_hellman(&X25519PublicKey::from(q_s));
    if bool::from(ss_x25519.as_bytes().ct_eq(&[0u8; X25519_KEY_LEN])) {
        return Err("all-zero X25519 shared secret rejected (RFC 7748)".into());
    }

    let mut hasher = Sha256::new();
    hasher.update(ss_mlkem.as_slice());
    hasher.update(ss_x25519.as_bytes());
    Ok(hasher.finalize().into())
}

/// Encode the 32-byte `mlkem768x25519-sha256` shared secret `K` as an SSH `string`
/// (always 36 bytes: `uint32(32) || K`), NOT an `mpint`.
///
/// Cite: `draft-ietf-sshm-mlkem-hybrid-kex` §3.3, OpenSSH `PROTOCOL` §1.10.
pub fn encode_hybrid_k_string(shared_k: &[u8; 32]) -> Vec<u8> {
    encode_ssh_string(shared_k)
}

/// Compute the `mlkem768x25519-sha256` exchange hash `H`:
/// `SHA-256(string V_C || string V_S || string I_C || string I_S || string K_S || string C_INIT || string S_REPLY || string K)`.
///
/// `v_c` and `v_s` MUST omit trailing CR/LF. `shared_k` is encoded as an SSH `string` (32 bytes).
#[allow(clippy::too_many_arguments)]
pub fn compute_mlkem768x25519_exchange_hash(
    v_c: &[u8],
    v_s: &[u8],
    i_c: &[u8],
    i_s: &[u8],
    k_s: &[u8],
    c_init: &[u8],
    s_reply: &[u8],
    shared_k: &[u8; 32],
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(encode_ssh_string(v_c));
    h.update(encode_ssh_string(v_s));
    h.update(encode_ssh_string(i_c));
    h.update(encode_ssh_string(i_s));
    h.update(encode_ssh_string(k_s));
    h.update(encode_ssh_string(c_init));
    h.update(encode_ssh_string(s_reply));
    h.update(encode_hybrid_k_string(shared_k));
    h.finalize().into()
}

/// RFC 4253 §7.2 key derivation using SHA-256 with an explicit `session_id`
/// (preserved across session rekeying per RFC 4253 §9).
///
/// `encoded_k` is the pre-encoded shared secret: `mpint K` for Curve25519 ECDH,
/// or `string K` (36 bytes via [`encode_hybrid_k_string`]) for `mlkem768x25519-sha256`.
pub fn derive_ssh_key_sha256(
    encoded_k: &[u8],
    exchange_hash: &[u8],
    session_id: &[u8],
    letter: u8,
    out_len: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(out_len);
    while out.len() < out_len {
        let mut h = Sha256::new();
        h.update(encoded_k);
        h.update(exchange_hash);
        if out.is_empty() {
            h.update([letter]);
            h.update(session_id);
        } else {
            h.update(&out);
        }
        out.extend_from_slice(&h.finalize());
    }
    out.truncate(out_len);
    out
}

// ---------------------------------------------------------------------------
// (b) OpenSSH aes256-gcm (OpenSSH) AEAD Cipher (PROTOCOL §1.6 / RFC 5647)
// ---------------------------------------------------------------------------

/// OpenSSH `aes256-gcm (OpenSSH)` packet cipher state (one direction).
///
/// Wire packet layout (RFC 5647 §7.3, OpenSSH `PROTOCOL` §1.6):
/// - `uint32 packet_length` (cleartext, authenticated as 4-byte AAD)
/// - `AES-256-GCM(padding_length || payload || random_padding)` (`packet_length` bytes)
/// - `tag` (16 bytes)
///
/// Nonce layout (RFC 5647 §7.1):
/// `fixed[0..4] || u64_be(invocation_counter)[4..12]`, where `invocation_counter`
/// increments by 1 after every packet with wraparound exhaustion protection.
pub struct OpenSshAes256Gcm {
    key: LessSafeKey,
    fixed_iv: [u8; 4],
    invocation_counter: u64,
    packets_processed: u64,
    rng: SystemRandom,
}

impl OpenSshAes256Gcm {
    /// Create a new `aes256-gcm (OpenSSH)` cipher from a 32-byte key and 12-byte initial IV.
    pub fn new(key: &[u8], iv: &[u8]) -> Result<Self, String> {
        if key.len() != AES256_GCM_KEY_LEN {
            return Err(format!(
                "aes256-gcm key length {}, expected {AES256_GCM_KEY_LEN}",
                key.len()
            ));
        }
        if iv.len() != AES256_GCM_IV_LEN {
            return Err(format!(
                "aes256-gcm iv length {}, expected {AES256_GCM_IV_LEN}",
                iv.len()
            ));
        }
        let unbound = UnboundKey::new(&AES_256_GCM, key)
            .map_err(|_| "failed to initialize AES-256-GCM key".to_string())?;
        let mut fixed_iv = [0u8; 4];
        fixed_iv.copy_from_slice(&iv[..4]);
        let mut counter_bytes = [0u8; 8];
        counter_bytes.copy_from_slice(&iv[4..12]);
        Ok(Self {
            key: LessSafeKey::new(unbound),
            fixed_iv,
            invocation_counter: u64::from_be_bytes(counter_bytes),
            packets_processed: 0,
            rng: SystemRandom::new(),
        })
    }

    fn next_nonce(&mut self) -> Result<Nonce, String> {
        if self.packets_processed == u64::MAX {
            return Err("aes256-gcm invocation counter exhausted; rekey required".into());
        }
        let mut raw = [0u8; AES256_GCM_IV_LEN];
        raw[..4].copy_from_slice(&self.fixed_iv);
        raw[4..12].copy_from_slice(&self.invocation_counter.to_be_bytes());
        self.invocation_counter = self.invocation_counter.wrapping_add(1);
        self.packets_processed = self.packets_processed.saturating_add(1);
        Ok(Nonce::assume_unique_for_key(raw))
    }

    /// Encrypt and authenticate one SSH binary packet payload into wire bytes:
    /// `packet_length (4B AAD) || ciphertext (packet_length B) || tag (16B)`.
    pub fn seal_packet(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
        let mut padding_len = AES_BLOCK_SIZE - ((1 + payload.len()) % AES_BLOCK_SIZE);
        if padding_len < 4 {
            padding_len += AES_BLOCK_SIZE;
        }
        let packet_length = 1usize
            .checked_add(payload.len())
            .and_then(|n| n.checked_add(padding_len))
            .ok_or_else(|| "SSH packet length overflow".to_string())?;
        if packet_length > MAX_PACKET_LEN {
            return Err(format!(
                "SSH aes256-gcm packet length {packet_length} exceeds MAX_PACKET_LEN ({MAX_PACKET_LEN})"
            ));
        }
        let packet_length_u32 =
            u32::try_from(packet_length).map_err(|_| "SSH packet too large".to_string())?;
        let aad_bytes = packet_length_u32.to_be_bytes();

        let mut body = Vec::with_capacity(packet_length + AES256_GCM_TAG_LEN);
        body.push(padding_len as u8);
        body.extend_from_slice(payload);
        let pad_start = body.len();
        body.resize(packet_length, 0);
        self.rng
            .fill(&mut body[pad_start..])
            .map_err(|_| "CSPRNG failure generating SSH packet padding".to_string())?;

        let nonce = self.next_nonce()?;
        self.key
            .seal_in_place_append_tag(nonce, Aad::from(&aad_bytes), &mut body)
            .map_err(|_| "aes256-gcm seal failed".to_string())?;

        let mut wire = Vec::with_capacity(4 + body.len());
        wire.extend_from_slice(&aad_bytes);
        wire.extend_from_slice(&body);
        Ok(wire)
    }

    /// Read, authenticate, and decrypt one SSH binary packet from `reader`,
    /// enforcing [`MAX_PACKET_LEN`] bounds.
    pub fn open_packet(&mut self, reader: &mut impl Read) -> Result<Vec<u8>, String> {
        self.open_packet_with_limit(reader, MAX_PACKET_LEN)
    }

    /// Read, authenticate, and decrypt one SSH binary packet from `reader`,
    /// enforcing `min(max_payload + 256, MAX_PACKET_LEN)` bounds.
    pub fn open_packet_with_limit(
        &mut self,
        reader: &mut impl Read,
        max_payload: usize,
    ) -> Result<Vec<u8>, String> {
        let mut aad_bytes = [0u8; 4];
        reader
            .read_exact(&mut aad_bytes)
            .map_err(|e| e.to_string())?;
        let packet_length = u32::from_be_bytes(aad_bytes) as usize;
        let effective_max = max_payload.saturating_add(256).min(MAX_PACKET_LEN);
        if packet_length < AES_BLOCK_SIZE || packet_length > effective_max {
            return Err(format!(
                "SSH aes256-gcm packet length {packet_length} out of range ({AES_BLOCK_SIZE}..={effective_max})"
            ));
        }
        if !packet_length.is_multiple_of(AES_BLOCK_SIZE) {
            return Err(format!(
                "SSH aes256-gcm packet length {packet_length} not aligned to {AES_BLOCK_SIZE}-byte AES block (RFC 5647)"
            ));
        }

        let mut buf = vec![0u8; packet_length + AES256_GCM_TAG_LEN];
        reader.read_exact(&mut buf).map_err(|e| e.to_string())?;

        let nonce = self.next_nonce()?;
        let plaintext = self
            .key
            .open_in_place(nonce, Aad::from(&aad_bytes), &mut buf)
            .map_err(|_| "SSH aes256-gcm authentication tag mismatch".to_string())?;
        if plaintext.is_empty() {
            return Err("SSH aes256-gcm decrypted empty body".into());
        }
        let padding_len = plaintext[0] as usize;
        if padding_len < 4 || padding_len + 1 > plaintext.len() {
            return Err(format!(
                "SSH aes256-gcm invalid padding length {padding_len}"
            ));
        }
        let payload_end = plaintext.len() - padding_len;
        Ok(plaintext[1..payload_end].to_vec())
    }

    /// Seal one packet and write + flush it to `writer`, returning total wire bytes written.
    pub fn write_packet(
        &mut self,
        writer: &mut impl Write,
        payload: &[u8],
    ) -> Result<usize, String> {
        let wire = self.seal_packet(payload)?;
        writer.write_all(&wire).map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        Ok(wire.len())
    }
}

// ---------------------------------------------------------------------------
// (c) FIDO2 Security-Key Public Key Parsing & Signature Verification
// ---------------------------------------------------------------------------

/// Parsed `sk-ssh-ed25519 (OpenSSH)` public key (`PROTOCOL.u2f`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkEd25519PublicKey {
    pub public_key: [u8; 32],
    pub application: String,
}

/// Parsed `sk-ecdsa-sha2-nistp256 (OpenSSH)` public key (`PROTOCOL.u2f`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkEcdsaP256PublicKey {
    /// 65-byte uncompressed SEC1 point (`0x04 || X(32B) || Y(32B)`).
    pub q_point: [u8; 65],
    pub application: String,
}

/// Parsed standard `ecdsa-sha2-nistp256` public key (RFC 5656).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcdsaP256PublicKey {
    /// 65-byte uncompressed SEC1 point (`0x04 || X(32B) || Y(32B)`).
    pub q_point: [u8; 65],
}

/// Build an SSH wire blob for `sk-ssh-ed25519 (OpenSSH)`.
pub fn build_sk_ed25519_public_blob(pk32: &[u8; 32], application: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(encode_ssh_string(KEY_SK_ED25519_OPENSSH.as_bytes()));
    out.extend(encode_ssh_string(pk32));
    out.extend(encode_ssh_string(application.as_bytes()));
    out
}

/// Build an SSH wire blob for `sk-ecdsa-sha2-nistp256 (OpenSSH)`.
pub fn build_sk_ecdsa_p256_public_blob(q65: &[u8; 65], application: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(encode_ssh_string(KEY_SK_ECDSA_P256_OPENSSH.as_bytes()));
    out.extend(encode_ssh_string(b"nistp256"));
    out.extend(encode_ssh_string(q65));
    out.extend(encode_ssh_string(application.as_bytes()));
    out
}

/// Build an SSH wire blob for `ecdsa-sha2-nistp256`.
pub fn build_ecdsa_p256_public_blob(q65: &[u8; 65]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(encode_ssh_string(b"ecdsa-sha2-nistp256"));
    out.extend(encode_ssh_string(b"nistp256"));
    out.extend(encode_ssh_string(q65));
    out
}

/// Build the 69-byte FIDO2 signed payload per OpenSSH `PROTOCOL.u2f` §3:
/// `SHA-256(application) || byte flags || uint32 counter || SHA-256(data)`.
pub fn build_sk_signed_message(
    application: &str,
    flags: u8,
    counter: u32,
    data: &[u8],
) -> [u8; 69] {
    let app_hash = Sha256::digest(application.as_bytes());
    let data_hash = Sha256::digest(data);
    let mut msg = [0u8; 69];
    msg[0..32].copy_from_slice(&app_hash);
    msg[32] = flags;
    msg[33..37].copy_from_slice(&counter.to_be_bytes());
    msg[37..69].copy_from_slice(&data_hash);
    msg
}

/// Parse an `sk-ssh-ed25519 (OpenSSH)` public key wire blob.
pub fn parse_sk_ed25519_public_blob(blob: &[u8]) -> Result<SkEd25519PublicKey, String> {
    let mut off = 0usize;
    let alg = read_ssh_utf8(blob, &mut off)?;
    if alg != KEY_SK_ED25519_OPENSSH {
        return Err(format!("expected sk-ssh-ed25519 (OpenSSH), got {alg}"));
    }
    let pk_slice = read_ssh_slice(blob, &mut off)?;
    if pk_slice.len() != 32 {
        return Err(format!(
            "sk-ssh-ed25519 pubkey len {}, expected 32",
            pk_slice.len()
        ));
    }
    let application = read_ssh_utf8(blob, &mut off)?;
    if application.is_empty() {
        return Err("sk-ssh-ed25519 application string is empty".into());
    }
    if off != blob.len() {
        return Err("trailing bytes in sk-ssh-ed25519 public key blob".into());
    }
    let mut public_key = [0u8; 32];
    public_key.copy_from_slice(pk_slice);
    // Validate point decoding eagerly.
    VerifyingKey::from_bytes(&public_key)
        .map_err(|e| format!("invalid Ed25519 public key: {e}"))?;
    Ok(SkEd25519PublicKey {
        public_key,
        application: application.to_string(),
    })
}

/// Parse an `sk-ecdsa-sha2-nistp256 (OpenSSH)` public key wire blob.
pub fn parse_sk_ecdsa_p256_public_blob(blob: &[u8]) -> Result<SkEcdsaP256PublicKey, String> {
    let mut off = 0usize;
    let alg = read_ssh_utf8(blob, &mut off)?;
    if alg != KEY_SK_ECDSA_P256_OPENSSH {
        return Err(format!(
            "expected sk-ecdsa-sha2-nistp256 (OpenSSH), got {alg}"
        ));
    }
    let curve = read_ssh_utf8(blob, &mut off)?;
    if curve != "nistp256" {
        return Err(format!("expected nistp256 curve, got {curve}"));
    }
    let q_slice = read_ssh_slice(blob, &mut off)?;
    if q_slice.len() != 65 || q_slice[0] != 0x04 {
        return Err("sk-ecdsa-sha2-nistp256 Q point must be 65-byte uncompressed SEC1".into());
    }
    let application = read_ssh_utf8(blob, &mut off)?;
    if application.is_empty() {
        return Err("sk-ecdsa-sha2-nistp256 application string is empty".into());
    }
    if off != blob.len() {
        return Err("trailing bytes in sk-ecdsa-sha2-nistp256 public key blob".into());
    }
    let mut q_point = [0u8; 65];
    q_point.copy_from_slice(q_slice);
    Ok(SkEcdsaP256PublicKey {
        q_point,
        application: application.to_string(),
    })
}

/// Parse a standard `ecdsa-sha2-nistp256` public key wire blob.
pub fn parse_ecdsa_p256_public_blob(blob: &[u8]) -> Result<EcdsaP256PublicKey, String> {
    let mut off = 0usize;
    let alg = read_ssh_utf8(blob, &mut off)?;
    if alg != "ecdsa-sha2-nistp256" {
        return Err(format!("expected ecdsa-sha2-nistp256, got {alg}"));
    }
    let curve = read_ssh_utf8(blob, &mut off)?;
    if curve != "nistp256" {
        return Err(format!("expected nistp256 curve, got {curve}"));
    }
    let q_slice = read_ssh_slice(blob, &mut off)?;
    if q_slice.len() != 65 || q_slice[0] != 0x04 {
        return Err("ecdsa-sha2-nistp256 Q point must be 65-byte uncompressed SEC1".into());
    }
    if off != blob.len() {
        return Err("trailing bytes in ecdsa-sha2-nistp256 public key blob".into());
    }
    let mut q_point = [0u8; 65];
    q_point.copy_from_slice(q_slice);
    Ok(EcdsaP256PublicKey { q_point })
}

/// Verify an `sk-ssh-ed25519 (OpenSSH)` signature blob against `pubkey_blob` and `data`.
///
/// Checks `flags & 0x01 != 0` (user presence) when `require_user_presence` is `true`,
/// and `flags & 0x04 != 0` (user verified) when `require_user_verification` is `true`.
/// Returns `(flags, counter)` on success.
pub fn verify_sk_ed25519_signature(
    pubkey_blob: &[u8],
    data: &[u8],
    sig_blob: &[u8],
    require_user_presence: bool,
    require_user_verification: bool,
) -> Result<(u8, u32), String> {
    let pk = parse_sk_ed25519_public_blob(pubkey_blob)?;
    let mut off = 0usize;
    let sig_alg = read_ssh_utf8(sig_blob, &mut off)?;
    if sig_alg != KEY_SK_ED25519_OPENSSH {
        return Err(format!("sk-ssh-ed25519 signature alg mismatch: {sig_alg}"));
    }
    let sig_raw = read_ssh_slice(sig_blob, &mut off)?;
    if sig_raw.len() != 64 {
        return Err(format!(
            "sk-ssh-ed25519 sig len {}, expected 64",
            sig_raw.len()
        ));
    }
    let flags = read_u8(sig_blob, &mut off)?;
    let counter = read_u32(sig_blob, &mut off)?;
    if off != sig_blob.len() {
        return Err("trailing bytes in sk-ssh-ed25519 signature blob".into());
    }
    if require_user_presence && (flags & FIDO_FLAG_USER_PRESENCE) == 0 {
        return Err("sk-ssh-ed25519 user presence flag (0x01) not set".into());
    }
    if require_user_verification && (flags & FIDO_FLAG_USER_VERIFIED) == 0 {
        return Err("sk-ssh-ed25519 user verification flag (0x04) not set".into());
    }

    let signed_msg = build_sk_signed_message(&pk.application, flags, counter, data);
    let vk = VerifyingKey::from_bytes(&pk.public_key)
        .map_err(|e| format!("invalid Ed25519 verifying key: {e}"))?;
    let mut sig_arr = [0u8; 64];
    sig_arr.copy_from_slice(sig_raw);
    let sig = Signature::from_bytes(&sig_arr);
    vk.verify(&signed_msg, &sig)
        .map_err(|e| format!("sk-ssh-ed25519 signature verification failed: {e}"))?;
    Ok((flags, counter))
}

/// Verify an `sk-ecdsa-sha2-nistp256 (OpenSSH)` signature blob against `pubkey_blob` and `data`.
///
/// Checks `flags & 0x01 != 0` when `require_user_presence` is `true`, and
/// `flags & 0x04 != 0` when `require_user_verification` is `true`.
/// Returns `(flags, counter)` on success.
pub fn verify_sk_ecdsa_p256_signature(
    pubkey_blob: &[u8],
    data: &[u8],
    sig_blob: &[u8],
    require_user_presence: bool,
    require_user_verification: bool,
) -> Result<(u8, u32), String> {
    let pk = parse_sk_ecdsa_p256_public_blob(pubkey_blob)?;
    let mut off = 0usize;
    let sig_alg = read_ssh_utf8(sig_blob, &mut off)?;
    if sig_alg != KEY_SK_ECDSA_P256_OPENSSH {
        return Err(format!(
            "sk-ecdsa-sha2-nistp256 signature alg mismatch: {sig_alg}"
        ));
    }
    let sig_inner = read_ssh_slice(sig_blob, &mut off)?;
    let flags = read_u8(sig_blob, &mut off)?;
    let counter = read_u32(sig_blob, &mut off)?;
    if off != sig_blob.len() {
        return Err("trailing bytes in sk-ecdsa-sha2-nistp256 signature blob".into());
    }
    if require_user_presence && (flags & FIDO_FLAG_USER_PRESENCE) == 0 {
        return Err("sk-ecdsa-sha2-nistp256 user presence flag (0x01) not set".into());
    }
    if require_user_verification && (flags & FIDO_FLAG_USER_VERIFIED) == 0 {
        return Err("sk-ecdsa-sha2-nistp256 user verification flag (0x04) not set".into());
    }

    let rs_fixed = decode_ecdsa_p256_sig_inner(sig_inner)?;
    let signed_msg = build_sk_signed_message(&pk.application, flags, counter, data);
    let verifier = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &pk.q_point);
    verifier
        .verify(&signed_msg, &rs_fixed)
        .map_err(|_| "sk-ecdsa-sha2-nistp256 signature verification failed".to_string())?;
    Ok((flags, counter))
}

/// Verify a standard `ssh-ed25519` or `ecdsa-sha2-nistp256` signature over `data`.
pub fn verify_standard_ssh_signature(
    pubkey_blob: &[u8],
    data: &[u8],
    sig_blob: &[u8],
) -> Result<(), String> {
    let mut pk_off = 0usize;
    let pk_alg = read_ssh_utf8(pubkey_blob, &mut pk_off)?;
    match pk_alg {
        "ssh-ed25519" => {
            let pk_bytes = read_ssh_slice(pubkey_blob, &mut pk_off)?;
            if pk_bytes.len() != 32 || pk_off != pubkey_blob.len() {
                return Err("malformed ssh-ed25519 public key blob".into());
            }
            let mut pk_arr = [0u8; 32];
            pk_arr.copy_from_slice(pk_bytes);
            let vk = VerifyingKey::from_bytes(&pk_arr)
                .map_err(|e| format!("invalid ssh-ed25519 key: {e}"))?;

            let mut sig_off = 0usize;
            let sig_alg = read_ssh_utf8(sig_blob, &mut sig_off)?;
            if sig_alg != "ssh-ed25519" {
                return Err(format!("expected ssh-ed25519 signature, got {sig_alg}"));
            }
            let sig_raw = read_ssh_slice(sig_blob, &mut sig_off)?;
            if sig_raw.len() != 64 || sig_off != sig_blob.len() {
                return Err("malformed ssh-ed25519 signature blob".into());
            }
            let mut sig_arr = [0u8; 64];
            sig_arr.copy_from_slice(sig_raw);
            vk.verify(data, &Signature::from_bytes(&sig_arr))
                .map_err(|e| format!("ssh-ed25519 signature verify failed: {e}"))
        }
        "ecdsa-sha2-nistp256" => {
            let pk = parse_ecdsa_p256_public_blob(pubkey_blob)?;
            let mut sig_off = 0usize;
            let sig_alg = read_ssh_utf8(sig_blob, &mut sig_off)?;
            if sig_alg != "ecdsa-sha2-nistp256" {
                return Err(format!(
                    "expected ecdsa-sha2-nistp256 signature, got {sig_alg}"
                ));
            }
            let sig_inner = read_ssh_slice(sig_blob, &mut sig_off)?;
            if sig_off != sig_blob.len() {
                return Err("trailing bytes in ecdsa-sha2-nistp256 signature blob".into());
            }
            let rs_fixed = decode_ecdsa_p256_sig_inner(sig_inner)?;
            let verifier = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &pk.q_point);
            verifier
                .verify(data, &rs_fixed)
                .map_err(|_| "ecdsa-sha2-nistp256 signature verify failed".to_string())
        }
        other => Err(format!("unsupported SSH public key algorithm: {other}")),
    }
}

/// Verify a user authentication signature for any supported non-certificate public key blob
/// (`ssh-ed25519`, `ecdsa-sha2-nistp256`, `sk-ssh-ed25519 (OpenSSH)`,
/// `sk-ecdsa-sha2-nistp256 (OpenSSH)`).
pub fn verify_ssh_user_key_signature(
    pubkey_blob: &[u8],
    challenge: &[u8],
    sig_blob: &[u8],
    require_user_presence: bool,
    require_user_verification: bool,
) -> Result<(), String> {
    let mut off = 0usize;
    let pk_alg = read_ssh_utf8(pubkey_blob, &mut off)?;
    match pk_alg {
        "ssh-ed25519" | "ecdsa-sha2-nistp256" => {
            if require_user_verification {
                return Err(format!(
                    "user verification (verify-required) cannot be satisfied by non-FIDO2 key algorithm {pk_alg}"
                ));
            }
            verify_standard_ssh_signature(pubkey_blob, challenge, sig_blob)
        }
        KEY_SK_ED25519_OPENSSH => verify_sk_ed25519_signature(
            pubkey_blob,
            challenge,
            sig_blob,
            require_user_presence,
            require_user_verification,
        )
        .map(|_| ()),
        KEY_SK_ECDSA_P256_OPENSSH => verify_sk_ecdsa_p256_signature(
            pubkey_blob,
            challenge,
            sig_blob,
            require_user_presence,
            require_user_verification,
        )
        .map(|_| ()),
        other => Err(format!("unsupported user key algorithm: {other}")),
    }
}

// ---------------------------------------------------------------------------
// (d) OpenSSH Certificate Authority v01 Parsing & Validation (PROTOCOL.certkeys)
// ---------------------------------------------------------------------------

/// Verified OpenSSH v01 user certificate metadata and extracted inner public key blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSshCert {
    pub cert_type_name: String,
    /// Inner non-certificate public key wire blob (`ssh-ed25519`, `sk-ssh-ed25519 (OpenSSH)`,
    /// `ecdsa-sha2-nistp256`, or `sk-ecdsa-sha2-nistp256 (OpenSSH)`).
    pub inner_key_blob: Vec<u8>,
    pub serial: u64,
    pub key_id: String,
    pub valid_principals: Vec<String>,
    pub valid_after: u64,
    pub valid_before: u64,
    pub ca_key_blob: Vec<u8>,
    pub require_user_verification: bool,
    pub no_touch_required: bool,
}

fn parse_packed_strings(raw: &[u8]) -> Result<Vec<String>, String> {
    let mut off = 0usize;
    let mut out = Vec::new();
    while off < raw.len() {
        let s = read_ssh_utf8(raw, &mut off)?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn parse_packed_kv_pairs(raw: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut off = 0usize;
    let mut out = Vec::new();
    while off < raw.len() {
        let name = read_ssh_utf8(raw, &mut off)?.to_string();
        let data = read_ssh_slice(raw, &mut off)?.to_vec();
        out.push((name, data));
    }
    Ok(out)
}

/// Returns `true` if `alg` is a supported OpenSSH v01 certificate type name.
pub fn is_supported_openssh_cert_type(alg: &str) -> bool {
    matches!(
        alg,
        CERT_ED25519_V01_OPENSSH
            | CERT_SK_ED25519_V01_OPENSSH
            | CERT_ECDSA_P256_V01_OPENSSH
            | CERT_SK_ECDSA_P256_V01_OPENSSH
    )
}

/// Parse and validate an OpenSSH v01 user certificate (`PROTOCOL.certkeys`).
///
/// Enforces:
/// 1. Supported certificate type (`ssh-ed25519-cert-v01 (OpenSSH)`,
///    `sk-ssh-ed25519-cert-v01 (OpenSSH)`, `ecdsa-sha2-nistp256-cert-v01 (OpenSSH)`,
///    `sk-ecdsa-sha2-nistp256-cert-v01 (OpenSSH)`).
/// 2. `cert_type == SSH_CERT_TYPE_USER (1)`.
/// 3. CA `signature_key` matches one of `trusted_ca_blobs` (constant-time equality check
///    over exact wire blob) and is a non-certificate CA key (`ssh-ed25519` or
///    `ecdsa-sha2-nistp256`).
/// 4. Valid CA signature over `cert_blob[..sig_offset]`.
/// 5. Validity window `valid_after <= now_unix < valid_before` (and `valid_after < valid_before`).
/// 6. `valid_principals` is empty (wildcard) or contains `expected_principal`.
/// 7. Fail-closed rejection of any unknown or unenforced critical options
///    (only `verify-required` is enforced and permitted).
pub fn verify_openssh_user_cert(
    cert_blob: &[u8],
    trusted_ca_blobs: &[Vec<u8>],
    expected_principal: &str,
    now_unix: u64,
) -> Result<VerifiedSshCert, String> {
    let mut off = 0usize;
    let cert_type_name = read_ssh_utf8(cert_blob, &mut off)?.to_string();
    let _nonce = read_ssh_slice(cert_blob, &mut off)?;

    let inner_key_blob = match cert_type_name.as_str() {
        CERT_ED25519_V01_OPENSSH => {
            let pk = read_ssh_slice(cert_blob, &mut off)?;
            if pk.len() != 32 {
                return Err(format!("cert ed25519 pubkey len {}, expected 32", pk.len()));
            }
            let mut pk_arr = [0u8; 32];
            pk_arr.copy_from_slice(pk);
            VerifyingKey::from_bytes(&pk_arr)
                .map_err(|e| format!("cert inner ed25519 key invalid: {e}"))?;
            let mut inner = Vec::with_capacity(4 + 11 + 4 + 32);
            inner.extend(encode_ssh_string(b"ssh-ed25519"));
            inner.extend(encode_ssh_string(pk));
            inner
        }
        CERT_SK_ED25519_V01_OPENSSH => {
            let pk = read_ssh_slice(cert_blob, &mut off)?;
            if pk.len() != 32 {
                return Err(format!(
                    "cert sk-ed25519 pubkey len {}, expected 32",
                    pk.len()
                ));
            }
            let application = read_ssh_utf8(cert_blob, &mut off)?;
            if application.is_empty() {
                return Err("cert sk-ed25519 application is empty".into());
            }
            let mut pk_arr = [0u8; 32];
            pk_arr.copy_from_slice(pk);
            VerifyingKey::from_bytes(&pk_arr)
                .map_err(|e| format!("cert inner sk-ed25519 key invalid: {e}"))?;
            build_sk_ed25519_public_blob(&pk_arr, application)
        }
        CERT_ECDSA_P256_V01_OPENSSH => {
            let curve = read_ssh_utf8(cert_blob, &mut off)?;
            if curve != "nistp256" {
                return Err(format!("cert ecdsa curve {curve} != nistp256"));
            }
            let q = read_ssh_slice(cert_blob, &mut off)?;
            if q.len() != 65 || q[0] != 0x04 {
                return Err("cert ecdsa Q point must be 65-byte uncompressed SEC1".into());
            }
            let mut q_arr = [0u8; 65];
            q_arr.copy_from_slice(q);
            build_ecdsa_p256_public_blob(&q_arr)
        }
        CERT_SK_ECDSA_P256_V01_OPENSSH => {
            let curve = read_ssh_utf8(cert_blob, &mut off)?;
            if curve != "nistp256" {
                return Err(format!("cert sk-ecdsa curve {curve} != nistp256"));
            }
            let q = read_ssh_slice(cert_blob, &mut off)?;
            if q.len() != 65 || q[0] != 0x04 {
                return Err("cert sk-ecdsa Q point must be 65-byte uncompressed SEC1".into());
            }
            let application = read_ssh_utf8(cert_blob, &mut off)?;
            if application.is_empty() {
                return Err("cert sk-ecdsa application is empty".into());
            }
            let mut q_arr = [0u8; 65];
            q_arr.copy_from_slice(q);
            build_sk_ecdsa_p256_public_blob(&q_arr, application)
        }
        other => {
            return Err(format!("unsupported OpenSSH certificate type: {other}"));
        }
    };

    let serial = read_u64(cert_blob, &mut off)?;
    let cert_type = read_u32(cert_blob, &mut off)?;
    let key_id = read_ssh_utf8(cert_blob, &mut off)?.to_string();
    let valid_principals_raw = read_ssh_slice(cert_blob, &mut off)?;
    let valid_after = read_u64(cert_blob, &mut off)?;
    let valid_before = read_u64(cert_blob, &mut off)?;
    let critical_options_raw = read_ssh_slice(cert_blob, &mut off)?;
    let extensions_raw = read_ssh_slice(cert_blob, &mut off)?;
    let _reserved = read_ssh_slice(cert_blob, &mut off)?;
    let signature_key = read_ssh_slice(cert_blob, &mut off)?.to_vec();
    let sig_offset = off;
    let signature = read_ssh_slice(cert_blob, &mut off)?;
    if off != cert_blob.len() {
        return Err("trailing bytes after OpenSSH certificate signature".into());
    }

    if cert_type != SSH_CERT_TYPE_USER {
        return Err(format!(
            "OpenSSH certificate type {cert_type} is not USER ({SSH_CERT_TYPE_USER})"
        ));
    }

    // Check CA trust before spending time on signature verification.
    if trusted_ca_blobs.is_empty() {
        return Err("no trusted SSH user CA keys configured".into());
    }
    let ca_trusted = trusted_ca_blobs.iter().any(|ca| {
        ca.len() == signature_key.len() && bool::from(ca.as_slice().ct_eq(signature_key.as_slice()))
    });
    if !ca_trusted {
        return Err("OpenSSH certificate signed by untrusted CA".into());
    }

    // Verify CA signature over all bytes preceding the signature field.
    verify_standard_ssh_signature(&signature_key, &cert_blob[..sig_offset], signature)
        .map_err(|e| format!("OpenSSH certificate CA signature invalid: {e}"))?;

    // Check validity interval: valid_after <= now_unix < valid_before.
    if valid_before <= valid_after {
        return Err("OpenSSH certificate has invalid empty validity window".into());
    }
    if now_unix < valid_after {
        return Err(format!(
            "OpenSSH certificate not yet valid (now={now_unix} < valid_after={valid_after})"
        ));
    }
    if now_unix >= valid_before {
        return Err(format!(
            "OpenSSH certificate expired (now={now_unix} >= valid_before={valid_before})"
        ));
    }

    // Check principals.
    let valid_principals = parse_packed_strings(valid_principals_raw)?;
    if !valid_principals.is_empty() && !valid_principals.iter().any(|p| p == expected_principal) {
        return Err(format!(
            "principal '{expected_principal}' not authorized by OpenSSH certificate"
        ));
    }

    // Enforce critical options fail-closed per PROTOCOL.certkeys.
    let critical_options = parse_packed_kv_pairs(critical_options_raw)?;
    let mut require_user_verification = false;
    for (opt_name, opt_data) in critical_options {
        if opt_name == "verify-required" {
            if !opt_data.is_empty() {
                return Err(
                    "OpenSSH certificate critical option verify-required must have empty data"
                        .into(),
                );
            }
            require_user_verification = true;
        } else {
            return Err(format!(
                "unrecognized or unsupported critical option in OpenSSH certificate: {opt_name}"
            ));
        }
    }
    let is_sk_cert = matches!(
        cert_type_name.as_str(),
        CERT_SK_ED25519_V01_OPENSSH | CERT_SK_ECDSA_P256_V01_OPENSSH
    );
    if require_user_verification && !is_sk_cert {
        return Err(format!(
            "OpenSSH certificate critical option verify-required cannot be satisfied by non-FIDO2 certificate type {cert_type_name}"
        ));
    }

    // Parse extensions (unknown extensions ignored per PROTOCOL.certkeys).
    let extensions = parse_packed_kv_pairs(extensions_raw)?;
    let no_touch_required = extensions
        .iter()
        .any(|(name, _)| name == "no-touch-required");

    Ok(VerifiedSshCert {
        cert_type_name,
        inner_key_blob,
        serial,
        key_id,
        valid_principals,
        valid_after,
        valid_before,
        ca_key_blob: signature_key,
        require_user_verification,
        no_touch_required,
    })
}

/// Deterministic helper to build a signed `ssh-ed25519-cert-v01 (OpenSSH)` user certificate
/// (signed by an Ed25519 CA) for tests and fixtures.
#[allow(clippy::too_many_arguments)]
pub fn build_test_ed25519_user_cert(
    user_pubkey: &[u8; 32],
    ca_signing_key: &SigningKey,
    serial: u64,
    key_id: &str,
    valid_principals: &[&str],
    valid_after: u64,
    valid_before: u64,
    critical_options: &[(&str, &[u8])],
    extensions: &[(&str, &[u8])],
) -> Vec<u8> {
    let mut ca_pub_blob = Vec::with_capacity(4 + 11 + 4 + 32);
    ca_pub_blob.extend(encode_ssh_string(b"ssh-ed25519"));
    ca_pub_blob.extend(encode_ssh_string(ca_signing_key.verifying_key().as_bytes()));

    let mut principals_packed = Vec::new();
    for p in valid_principals {
        principals_packed.extend(encode_ssh_string(p.as_bytes()));
    }

    let mut crit_packed = Vec::new();
    for (k, v) in critical_options {
        crit_packed.extend(encode_ssh_string(k.as_bytes()));
        crit_packed.extend(encode_ssh_string(v));
    }

    let mut ext_packed = Vec::new();
    for (k, v) in extensions {
        ext_packed.extend(encode_ssh_string(k.as_bytes()));
        ext_packed.extend(encode_ssh_string(v));
    }

    let nonce = [0x42u8; 32];
    let mut body = Vec::new();
    body.extend(encode_ssh_string(CERT_ED25519_V01_OPENSSH.as_bytes()));
    body.extend(encode_ssh_string(&nonce));
    body.extend(encode_ssh_string(user_pubkey));
    body.extend_from_slice(&serial.to_be_bytes());
    body.extend_from_slice(&SSH_CERT_TYPE_USER.to_be_bytes());
    body.extend(encode_ssh_string(key_id.as_bytes()));
    body.extend(encode_ssh_string(&principals_packed));
    body.extend_from_slice(&valid_after.to_be_bytes());
    body.extend_from_slice(&valid_before.to_be_bytes());
    body.extend(encode_ssh_string(&crit_packed));
    body.extend(encode_ssh_string(&ext_packed));
    body.extend(encode_ssh_string(&[])); // reserved
    body.extend(encode_ssh_string(&ca_pub_blob));

    let ca_sig = ca_signing_key.sign(&body);
    let mut ca_sig_blob = Vec::new();
    ca_sig_blob.extend(encode_ssh_string(b"ssh-ed25519"));
    ca_sig_blob.extend(encode_ssh_string(&ca_sig.to_bytes()));

    body.extend(encode_ssh_string(&ca_sig_blob));
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use std::io::Cursor;

    fn sign_sk_ed25519_blob(
        sk: &SigningKey,
        application: &str,
        flags: u8,
        counter: u32,
        data: &[u8],
    ) -> Vec<u8> {
        let msg = build_sk_signed_message(application, flags, counter, data);
        let sig = sk.sign(&msg);
        let mut out = Vec::new();
        out.extend(encode_ssh_string(KEY_SK_ED25519_OPENSSH.as_bytes()));
        out.extend(encode_ssh_string(&sig.to_bytes()));
        out.push(flags);
        out.extend_from_slice(&counter.to_be_bytes());
        out
    }

    fn generate_p256_keypair() -> (EcdsaKeyPair, [u8; 65]) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .expect("generate p256 pkcs8");
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .expect("load p256 kp");
        let pub_bytes = kp.public_key().as_ref();
        assert_eq!(pub_bytes.len(), 65);
        assert_eq!(pub_bytes[0], 0x04);
        let mut q = [0u8; 65];
        q.copy_from_slice(pub_bytes);
        (kp, q)
    }

    fn sign_sk_ecdsa_p256_blob(
        kp: &EcdsaKeyPair,
        application: &str,
        flags: u8,
        counter: u32,
        data: &[u8],
    ) -> Vec<u8> {
        let rng = SystemRandom::new();
        let msg = build_sk_signed_message(application, flags, counter, data);
        let sig = kp.sign(&rng, &msg).expect("p256 sign");
        let rs_fixed: [u8; 64] = sig.as_ref().try_into().expect("64B fixed sig");
        let inner = encode_ecdsa_p256_sig_inner(&rs_fixed);
        let mut out = Vec::new();
        out.extend(encode_ssh_string(KEY_SK_ECDSA_P256_OPENSSH.as_bytes()));
        out.extend(encode_ssh_string(&inner));
        out.push(flags);
        out.extend_from_slice(&counter.to_be_bytes());
        out
    }

    #[test]
    fn mlkem768x25519_roundtrip_and_tamper_reject() {
        let (state, c_init) = client_init_mlkem768x25519();
        assert_eq!(c_init.len(), MLKEM768X25519_C_INIT_LEN);
        assert_eq!(c_init.len(), 1216);

        let (s_reply, k_server) = server_reply_mlkem768x25519(&c_init).expect("server reply");
        assert_eq!(s_reply.len(), MLKEM768X25519_S_REPLY_LEN);
        assert_eq!(s_reply.len(), 1120);

        let k_client = client_finish_mlkem768x25519(state, &s_reply).expect("client finish");
        assert_eq!(k_server, k_client);

        // Wrong C_INIT length rejected.
        assert!(server_reply_mlkem768x25519(&c_init[..1215]).is_err());

        // All-zero X25519 public key produces all-zero DH secret and MUST be rejected.
        let mut bad_x25519 = c_init.clone();
        bad_x25519[MLKEM768_EK_LEN..].fill(0);
        let err = server_reply_mlkem768x25519(&bad_x25519).unwrap_err();
        assert!(err.contains("all-zero"), "{err}");

        // Tampered ML-KEM ciphertext triggers FIPS 203 implicit rejection -> different K.
        let (state2, c_init2) = client_init_mlkem768x25519();
        let (mut s_reply2, k_server2) = server_reply_mlkem768x25519(&c_init2).expect("reply2");
        s_reply2[0] ^= 0xff;
        let k_client2 = client_finish_mlkem768x25519(state2, &s_reply2).expect("decap2");
        assert_ne!(k_server2, k_client2);

        // Wrong S_REPLY length rejected.
        let (state3, _) = client_init_mlkem768x25519();
        assert!(client_finish_mlkem768x25519(state3, &s_reply[..100]).is_err());
    }

    #[test]
    fn mlkem768x25519_k_encoded_as_string_not_mpint_in_hash_and_kdf() {
        // High bit set (0x80) and leading zero (0x00) cases would differ under mpint encoding,
        // but MUST remain exact 32-byte SSH string (36 bytes total) for mlkem768x25519-sha256.
        let mut k_high = [0x11u8; 32];
        k_high[0] = 0x80;
        let enc_high = encode_hybrid_k_string(&k_high);
        assert_eq!(enc_high.len(), 36);
        assert_eq!(&enc_high[..4], &32u32.to_be_bytes());
        assert_eq!(enc_high[4], 0x80);

        let mut k_zero = [0x22u8; 32];
        k_zero[0] = 0x00;
        let enc_zero = encode_hybrid_k_string(&k_zero);
        assert_eq!(enc_zero.len(), 36);
        assert_eq!(&enc_zero[..4], &32u32.to_be_bytes());
        assert_eq!(enc_zero[4], 0x00);

        let h = compute_mlkem768x25519_exchange_hash(
            b"SSH-2.0-client",
            b"SSH-2.0-arks",
            b"i_c",
            b"i_s",
            b"k_s",
            b"c_init",
            b"s_reply",
            &k_high,
        );
        // Independent manual recomputation using string(K).
        let mut manual = Sha256::new();
        for field in [
            b"SSH-2.0-client".as_slice(),
            b"SSH-2.0-arks",
            b"i_c",
            b"i_s",
            b"k_s",
            b"c_init",
            b"s_reply",
            &k_high,
        ] {
            manual.update((field.len() as u32).to_be_bytes());
            manual.update(field);
        }
        let expected: [u8; 32] = manual.finalize().into();
        assert_eq!(h, expected);

        // Verify KDF distinguishes exchange_hash vs session_id during rekeying.
        let sid = [0x99u8; 32];
        let k_rekey = derive_ssh_key_sha256(&enc_high, &h, &sid, b'C', 64);
        let k_initial = derive_ssh_key_sha256(&enc_high, &h, &h, b'C', 64);
        assert_eq!(k_rekey.len(), 64);
        assert_ne!(k_rekey, k_initial);
    }

    #[test]
    fn aes256_gcm_multi_packet_roundtrip_and_tamper_reject() {
        let key = [0x4du8; 32];
        let iv = [
            0x01, 0x02, 0x03, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xfe,
        ];
        let mut sender = OpenSshAes256Gcm::new(&key, &iv).expect("sender");
        let mut receiver = OpenSshAes256Gcm::new(&key, &iv).expect("receiver");

        let payloads: &[&[u8]] = &[
            b"",
            b"hello aes256-gcm (OpenSSH)",
            &[0xabu8; 1024],
            &[0xcdu8; 4096],
        ];
        let mut wire_stream = Vec::new();
        for p in payloads {
            let pkt = sender.seal_packet(p).expect("seal");
            let plen = u32::from_be_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]) as usize;
            assert_eq!(plen % AES_BLOCK_SIZE, 0);
            assert_eq!(pkt.len(), 4 + plen + AES256_GCM_TAG_LEN);
            wire_stream.extend_from_slice(&pkt);
        }

        let mut cur = Cursor::new(wire_stream);
        for expected in payloads {
            let got = receiver.open_packet(&mut cur).expect("open");
            assert_eq!(got.as_slice(), *expected);
        }

        // Tamper ciphertext byte -> tag mismatch.
        let mut bad_ct = sender.seal_packet(b"authenticated-body").expect("seal");
        bad_ct[5] ^= 0x01;
        let mut r2 = OpenSshAes256Gcm::new(&key, &iv).expect("r2");
        // Advance r2 to same counter position (4 packets).
        for _ in 0..4 {
            let _ = r2.next_nonce().expect("advance");
        }
        assert!(r2.open_packet(&mut Cursor::new(bad_ct)).is_err());

        // Tamper AAD (cleartext packet_length) or tag -> reject.
        let mut s_aad = OpenSshAes256Gcm::new(&key, &iv).expect("s_aad");
        let mut pkt = s_aad.seal_packet(b"aad-protected").expect("seal");
        let mut bad_tag = pkt.clone();
        let last = bad_tag.len() - 1;
        bad_tag[last] ^= 0x80;
        let mut r_tag = OpenSshAes256Gcm::new(&key, &iv).expect("r_tag");
        assert!(r_tag.open_packet(&mut Cursor::new(bad_tag)).is_err());

        // Tamper AAD length byte to oversized value -> bounds reject.
        pkt[0] = 0x7f;
        let mut r_len = OpenSshAes256Gcm::new(&key, &iv).expect("r_len");
        let err = r_len.open_packet(&mut Cursor::new(pkt)).unwrap_err();
        assert!(err.contains("out of range"), "{err}");

        // Counter wraparound exhaustion check.
        let mut exhausted = OpenSshAes256Gcm::new(&key, &iv).expect("exhausted");
        exhausted.packets_processed = u64::MAX;
        assert!(exhausted.seal_packet(b"nope").is_err());
    }

    #[test]
    fn fido2_sk_ed25519_verify_and_reject_cases() {
        let sk = SigningKey::from_bytes(&[0x33u8; 32]);
        let pk_blob = build_sk_ed25519_public_blob(sk.verifying_key().as_bytes(), "ssh:");
        let data = b"ssh-userauth-challenge-fido2-ed25519";

        let sig_ok = sign_sk_ed25519_blob(&sk, "ssh:", FIDO_FLAG_USER_PRESENCE, 42, data);
        let (flags, counter) =
            verify_sk_ed25519_signature(&pk_blob, data, &sig_ok, true, false).expect("valid sk");
        assert_eq!(flags, FIDO_FLAG_USER_PRESENCE);
        assert_eq!(counter, 42);

        // Tampered data -> reject.
        assert!(
            verify_sk_ed25519_signature(&pk_blob, b"wrong-data", &sig_ok, true, false).is_err()
        );

        // Wrong application -> reject.
        let sig_bad_app =
            sign_sk_ed25519_blob(&sk, "ssh:evil.invalid", FIDO_FLAG_USER_PRESENCE, 42, data);
        assert!(verify_sk_ed25519_signature(&pk_blob, data, &sig_bad_app, true, false).is_err());

        // Missing UP bit (flags = 0x00) rejected when required, accepted if no-touch-required.
        let sig_no_up = sign_sk_ed25519_blob(&sk, "ssh:", 0x00, 43, data);
        assert!(verify_sk_ed25519_signature(&pk_blob, data, &sig_no_up, true, false).is_err());
        assert!(verify_sk_ed25519_signature(&pk_blob, data, &sig_no_up, false, false).is_ok());

        // UV required enforces bit 0x04.
        assert!(verify_sk_ed25519_signature(&pk_blob, data, &sig_ok, true, true).is_err());
        let sig_uv = sign_sk_ed25519_blob(
            &sk,
            "ssh:",
            FIDO_FLAG_USER_PRESENCE | FIDO_FLAG_USER_VERIFIED,
            44,
            data,
        );
        assert!(verify_sk_ed25519_signature(&pk_blob, data, &sig_uv, true, true).is_ok());
    }

    #[test]
    fn fido2_sk_ecdsa_p256_verify_and_reject_cases() {
        let (kp, q) = generate_p256_keypair();
        let pk_blob = build_sk_ecdsa_p256_public_blob(&q, "ssh:");
        let data = b"ssh-userauth-challenge-fido2-p256";

        let sig_ok = sign_sk_ecdsa_p256_blob(&kp, "ssh:", FIDO_FLAG_USER_PRESENCE, 7, data);
        let (flags, counter) =
            verify_sk_ecdsa_p256_signature(&pk_blob, data, &sig_ok, true, false).expect("valid");
        assert_eq!(flags, FIDO_FLAG_USER_PRESENCE);
        assert_eq!(counter, 7);

        // Wrong data -> reject.
        assert!(verify_sk_ecdsa_p256_signature(&pk_blob, b"other", &sig_ok, true, false).is_err());

        // Wrong application -> reject.
        let sig_bad_app =
            sign_sk_ecdsa_p256_blob(&kp, "ssh:other", FIDO_FLAG_USER_PRESENCE, 8, data);
        assert!(verify_sk_ecdsa_p256_signature(&pk_blob, data, &sig_bad_app, true, false).is_err());

        // Missing UP flag -> reject.
        let sig_no_up = sign_sk_ecdsa_p256_blob(&kp, "ssh:", 0x00, 9, data);
        assert!(verify_sk_ecdsa_p256_signature(&pk_blob, data, &sig_no_up, true, false).is_err());
    }

    #[test]
    fn openssh_user_cert_v01_validation_matrix() {
        let user_sk = SigningKey::from_bytes(&[0x11u8; 32]);
        let ca_sk = SigningKey::from_bytes(&[0x22u8; 32]);
        let other_ca_sk = SigningKey::from_bytes(&[0x77u8; 32]);

        let mut ca_pub_blob = Vec::new();
        ca_pub_blob.extend(encode_ssh_string(b"ssh-ed25519"));
        ca_pub_blob.extend(encode_ssh_string(ca_sk.verifying_key().as_bytes()));

        let mut other_ca_blob = Vec::new();
        other_ca_blob.extend(encode_ssh_string(b"ssh-ed25519"));
        other_ca_blob.extend(encode_ssh_string(other_ca_sk.verifying_key().as_bytes()));

        let cert = build_test_ed25519_user_cert(
            user_sk.verifying_key().as_bytes(),
            &ca_sk,
            1001,
            "alice@arks-ca",
            &["alice", "deploy"],
            1_700_000_000,
            1_800_000_000,
            &[],
            &[("permit-pty", &[])],
        );

        // Valid cert passes.
        let verified = verify_openssh_user_cert(
            &cert,
            std::slice::from_ref(&ca_pub_blob),
            "alice",
            1_750_000_000,
        )
        .expect("valid cert");
        assert_eq!(verified.serial, 1001);
        assert_eq!(verified.key_id, "alice@arks-ca");
        assert_eq!(verified.valid_principals, vec!["alice", "deploy"]);

        // Expired cert rejected.
        let err_exp = verify_openssh_user_cert(
            &cert,
            std::slice::from_ref(&ca_pub_blob),
            "alice",
            1_800_000_000,
        )
        .unwrap_err();
        assert!(err_exp.contains("expired"), "{err_exp}");

        // Not-yet-valid cert rejected.
        let err_early = verify_openssh_user_cert(
            &cert,
            std::slice::from_ref(&ca_pub_blob),
            "alice",
            1_699_999_999,
        )
        .unwrap_err();
        assert!(err_early.contains("not yet valid"), "{err_early}");

        // Wrong principal rejected.
        let err_prin = verify_openssh_user_cert(
            &cert,
            std::slice::from_ref(&ca_pub_blob),
            "bob",
            1_750_000_000,
        )
        .unwrap_err();
        assert!(err_prin.contains("principal"), "{err_prin}");

        // Untrusted CA rejected.
        let err_ca = verify_openssh_user_cert(
            &cert,
            std::slice::from_ref(&other_ca_blob),
            "alice",
            1_750_000_000,
        )
        .unwrap_err();
        assert!(err_ca.contains("untrusted CA"), "{err_ca}");

        // Unknown critical option rejected fail-closed.
        let cert_crit = build_test_ed25519_user_cert(
            user_sk.verifying_key().as_bytes(),
            &ca_sk,
            1002,
            "alice@arks-ca",
            &["alice"],
            1_700_000_000,
            1_800_000_000,
            &[(
                concat!("unknown-critical", "@", "example.invalid"),
                b"value",
            )],
            &[],
        );
        let err_crit = verify_openssh_user_cert(
            &cert_crit,
            std::slice::from_ref(&ca_pub_blob),
            "alice",
            1_750_000_000,
        )
        .unwrap_err();
        assert!(err_crit.contains("critical option"), "{err_crit}");

        // Wildcard cert (empty principals) accepted for any principal.
        let cert_wild = build_test_ed25519_user_cert(
            user_sk.verifying_key().as_bytes(),
            &ca_sk,
            1003,
            "wildcard@arks-ca",
            &[],
            1_700_000_000,
            1_800_000_000,
            &[],
            &[],
        );
        assert!(
            verify_openssh_user_cert(&cert_wild, &[ca_pub_blob.clone()], "anyone", 1_750_000_000)
                .is_ok()
        );

        // P-256 CA signing an ecdsa-sha2-nistp256-cert-v01 (OpenSSH) cert.
        let (p256_ca, ca_q) = generate_p256_keypair();
        let (_user_p256, user_q) = generate_p256_keypair();
        let p256_ca_blob = build_ecdsa_p256_public_blob(&ca_q);
        let mut p256_cert = Vec::new();
        p256_cert.extend(encode_ssh_string(CERT_ECDSA_P256_V01_OPENSSH.as_bytes()));
        p256_cert.extend(encode_ssh_string(&[0x55u8; 32]));
        p256_cert.extend(encode_ssh_string(b"nistp256"));
        p256_cert.extend(encode_ssh_string(&user_q));
        p256_cert.extend_from_slice(&2001u64.to_be_bytes());
        p256_cert.extend_from_slice(&SSH_CERT_TYPE_USER.to_be_bytes());
        p256_cert.extend(encode_ssh_string(b"p256-user"));
        p256_cert.extend(encode_ssh_string(&encode_ssh_string(b"carol")));
        p256_cert.extend_from_slice(&1_700_000_000u64.to_be_bytes());
        p256_cert.extend_from_slice(&1_800_000_000u64.to_be_bytes());
        p256_cert.extend(encode_ssh_string(&[]));
        p256_cert.extend(encode_ssh_string(&[]));
        p256_cert.extend(encode_ssh_string(&[]));
        p256_cert.extend(encode_ssh_string(&p256_ca_blob));

        let rng = SystemRandom::new();
        let ca_sig_raw = p256_ca.sign(&rng, &p256_cert).expect("p256 ca sign");
        let rs: [u8; 64] = ca_sig_raw.as_ref().try_into().expect("64B");
        let mut ca_sig_blob = Vec::new();
        ca_sig_blob.extend(encode_ssh_string(b"ecdsa-sha2-nistp256"));
        ca_sig_blob.extend(encode_ssh_string(&encode_ecdsa_p256_sig_inner(&rs)));
        p256_cert.extend(encode_ssh_string(&ca_sig_blob));

        let v_p256 = verify_openssh_user_cert(&p256_cert, &[p256_ca_blob], "carol", 1_750_000_000)
            .expect("valid p256 cert");
        assert_eq!(v_p256.cert_type_name, CERT_ECDSA_P256_V01_OPENSSH);
        assert_eq!(v_p256.inner_key_blob, build_ecdsa_p256_public_blob(&user_q));
    }

    #[test]
    fn aes256_gcm_rejects_short_or_unaligned_packet_length() {
        let key = [0x5au8; 32];
        let iv = [0x09u8; 12];

        for short_len in [0u32, 5, 8, 15] {
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&short_len.to_be_bytes());
            pkt.resize(4 + (short_len as usize) + AES256_GCM_TAG_LEN, 0);
            let mut dec = OpenSshAes256Gcm::new(&key, &iv).expect("dec");
            let err = dec
                .open_packet_with_limit(&mut Cursor::new(pkt), MAX_PACKET_LEN)
                .unwrap_err();
            assert!(
                err.contains("out of range"),
                "short_len={short_len} err={err}"
            );
        }

        for unaligned_len in [17u32, 20, 24, 31, 47] {
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&unaligned_len.to_be_bytes());
            pkt.resize(4 + (unaligned_len as usize) + AES256_GCM_TAG_LEN, 0);
            let mut dec = OpenSshAes256Gcm::new(&key, &iv).expect("dec");
            let err = dec
                .open_packet_with_limit(&mut Cursor::new(pkt), MAX_PACKET_LEN)
                .unwrap_err();
            assert!(
                err.contains("not aligned"),
                "unaligned_len={unaligned_len} err={err}"
            );
        }
    }

    #[test]
    fn verify_required_fails_closed_for_non_sk_keys_and_non_empty_cert_opt_data() {
        let ed_sk = SigningKey::from_bytes(&[0x61u8; 32]);
        let mut ed_pub = Vec::new();
        ed_pub.extend(encode_ssh_string(b"ssh-ed25519"));
        ed_pub.extend(encode_ssh_string(ed_sk.verifying_key().as_bytes()));
        let challenge = b"uv-enforcement-challenge";
        let ed_sig = ed_sk.sign(challenge);
        let mut ed_sig_blob = Vec::new();
        ed_sig_blob.extend(encode_ssh_string(b"ssh-ed25519"));
        ed_sig_blob.extend(encode_ssh_string(&ed_sig.to_bytes()));

        // Valid ssh-ed25519 signature passes without UV, fails closed when UV is required.
        assert!(
            verify_ssh_user_key_signature(&ed_pub, challenge, &ed_sig_blob, true, false).is_ok()
        );
        let err_ed = verify_ssh_user_key_signature(&ed_pub, challenge, &ed_sig_blob, true, true)
            .unwrap_err();
        assert!(err_ed.contains("verify-required"), "{err_ed}");

        // Valid ecdsa-sha2-nistp256 signature also fails closed when UV is required.
        let (p256_kp, p256_q) = generate_p256_keypair();
        let p256_pub = build_ecdsa_p256_public_blob(&p256_q);
        let rng = SystemRandom::new();
        let raw_sig = p256_kp.sign(&rng, challenge).expect("p256 sign");
        let rs: [u8; 64] = raw_sig.as_ref().try_into().expect("64B");
        let mut p256_sig_blob = Vec::new();
        p256_sig_blob.extend(encode_ssh_string(b"ecdsa-sha2-nistp256"));
        p256_sig_blob.extend(encode_ssh_string(&encode_ecdsa_p256_sig_inner(&rs)));
        assert!(
            verify_ssh_user_key_signature(&p256_pub, challenge, &p256_sig_blob, true, false)
                .is_ok()
        );
        let err_p256 =
            verify_ssh_user_key_signature(&p256_pub, challenge, &p256_sig_blob, true, true)
                .unwrap_err();
        assert!(err_p256.contains("verify-required"), "{err_p256}");

        // Non-SK OpenSSH user cert with verify-required fails closed even with empty data.
        let ca_sk = SigningKey::from_bytes(&[0x62u8; 32]);
        let mut ca_pub = Vec::new();
        ca_pub.extend(encode_ssh_string(b"ssh-ed25519"));
        ca_pub.extend(encode_ssh_string(ca_sk.verifying_key().as_bytes()));

        let non_sk_uv_cert = build_test_ed25519_user_cert(
            ed_sk.verifying_key().as_bytes(),
            &ca_sk,
            3001,
            "ed-uv@arks-ca",
            &["alice"],
            1_700_000_000,
            1_800_000_000,
            &[("verify-required", &[])],
            &[],
        );
        let err_non_sk_cert = verify_openssh_user_cert(
            &non_sk_uv_cert,
            std::slice::from_ref(&ca_pub),
            "alice",
            1_750_000_000,
        )
        .unwrap_err();
        assert!(err_non_sk_cert.contains("non-FIDO2"), "{err_non_sk_cert}");

        // Helper to build sk-ssh-ed25519-cert-v01 (OpenSSH) with given critical options.
        let build_sk_cert = |crit: &[(&str, &[u8])]| -> Vec<u8> {
            let mut crit_packed = Vec::new();
            for (k, v) in crit {
                crit_packed.extend(encode_ssh_string(k.as_bytes()));
                crit_packed.extend(encode_ssh_string(v));
            }
            let mut body = Vec::new();
            body.extend(encode_ssh_string(CERT_SK_ED25519_V01_OPENSSH.as_bytes()));
            body.extend(encode_ssh_string(&[0x77u8; 32]));
            body.extend(encode_ssh_string(ed_sk.verifying_key().as_bytes()));
            body.extend(encode_ssh_string(b"ssh:"));
            body.extend_from_slice(&3002u64.to_be_bytes());
            body.extend_from_slice(&SSH_CERT_TYPE_USER.to_be_bytes());
            body.extend(encode_ssh_string(b"sk-uv@arks-ca"));
            body.extend(encode_ssh_string(&encode_ssh_string(b"alice")));
            body.extend_from_slice(&1_700_000_000u64.to_be_bytes());
            body.extend_from_slice(&1_800_000_000u64.to_be_bytes());
            body.extend(encode_ssh_string(&crit_packed));
            body.extend(encode_ssh_string(&[]));
            body.extend(encode_ssh_string(&[]));
            body.extend(encode_ssh_string(&ca_pub));
            let ca_sig = ca_sk.sign(&body);
            let mut ca_sig_blob = Vec::new();
            ca_sig_blob.extend(encode_ssh_string(b"ssh-ed25519"));
            ca_sig_blob.extend(encode_ssh_string(&ca_sig.to_bytes()));
            body.extend(encode_ssh_string(&ca_sig_blob));
            body
        };

        // SK cert with non-empty verify-required option data fails closed.
        let sk_bad_opt_cert = build_sk_cert(&[("verify-required", b"unexpected")]);
        let err_bad_data = verify_openssh_user_cert(
            &sk_bad_opt_cert,
            std::slice::from_ref(&ca_pub),
            "alice",
            1_750_000_000,
        )
        .unwrap_err();
        assert!(err_bad_data.contains("empty data"), "{err_bad_data}");

        // SK cert with empty verify-required option data succeeds and sets require_user_verification.
        let sk_ok_cert = build_sk_cert(&[("verify-required", &[])]);
        let verified = verify_openssh_user_cert(
            &sk_ok_cert,
            std::slice::from_ref(&ca_pub),
            "alice",
            1_750_000_000,
        )
        .expect("valid sk verify-required cert");
        assert!(verified.require_user_verification);
    }
}
