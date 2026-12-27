#[cfg(test)]
use super::SSH_DEFAULT_REKEY_BYTES;
use super::auth::{SshAuthIdentity, publickey_verify_scaffold};
use super::channel::{
    channel_git_hookup_scaffold, handle_userauth_request_partial, run_session_channel_pack,
};
use super::{
    HostEd25519, SSH_DEFAULT_REKEY_SECS, SshStage, build_kexinit_payload,
    curve25519_ecdh_selfcheck, read_ssh_bytes, read_ssh_name_list, read_ssh_packet,
    sign_ssh_ed25519, ssh_rekey_bytes_limit, ssh_string, write_ssh_packet,
};
use crate::ssh_openssh_chacha::OpenSshChaCha;
use crate::ssh_pq_crypto::{
    CIPHER_AES256_GCM_OPENSSH, KEX_MLKEM768X25519_SHA256, OpenSshAes256Gcm,
    compute_mlkem768x25519_exchange_hash, derive_ssh_key_sha256, encode_hybrid_k_string,
    server_reply_mlkem768x25519,
};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};
use x25519_dalek::{PublicKey, StaticSecret};

/// Encode the X25519 output string as the positive SSH `mpint K`.
///
/// RFC 8731 §3.1 deliberately reinterprets the returned octets directly as
/// an unsigned fixed-length integer in network byte order; it does not first
/// reverse X25519's little-endian field-element representation.
pub(super) fn x25519_shared_as_mpint(shared_wire: &[u8; 32]) -> Vec<u8> {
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

pub(super) fn encrypted_transport_selfcheck(encoded_k: &[u8], exchange_hash: &[u8]) -> String {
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
pub(super) fn write_encrypted_packet(
    stream: &mut TcpStream,
    cipher: &mut OpenSshChaCha,
    payload: &[u8],
) -> Result<(), String> {
    cipher.write_packet(stream, payload)
}

#[cfg(test)]
pub(super) fn read_encrypted_packet(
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
pub(super) struct SshTransport<'a> {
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
    pub(super) fn for_test(
        stream: &'a mut TcpStream,
        c2s: OpenSshChaCha,
        s2c: OpenSshChaCha,
    ) -> Self {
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

    pub(super) fn write_packet(&mut self, payload: &[u8]) -> Result<(), String> {
        if self.needs_rekey() {
            self.initiate_server_rekey()?;
        }
        self.write_raw(payload)
    }

    pub(super) fn read_packet(&mut self, max_payload: usize) -> Result<Vec<u8>, String> {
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

    pub(super) fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }

    /// Tells the client that nothing more comes; its messages can still be read.
    pub(super) fn stop_sending(&mut self) -> std::io::Result<()> {
        self.stream.shutdown(Shutdown::Write)
    }

    /// The address of this server that the client has reached.
    pub(super) fn local_ip(&self) -> Option<std::net::IpAddr> {
        self.stream.local_addr().ok().map(|a| a.ip())
    }

    pub(super) fn set_read_timeout(&mut self, dur: Option<Duration>) -> std::io::Result<()> {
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
    if let Ok(payload) = &next
        && payload.first() == Some(&5)
    {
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

/// Per RFC 4253 §7.1, a client's `first_kex_packet_follows` guess is right iff
/// its first offered KEX algorithm matches the server's first offered KEX
/// (`mlkem768x25519-sha256`) AND its first offered host-key algorithm matches
/// the server's first offered host-key algorithm.
pub(super) fn is_wrong_kex_guess(peer: &PeerKexInit, server_first_hostkey: &str) -> bool {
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

pub(super) struct PeerKexInit {
    pub(super) kex: Vec<String>,
    pub(super) hostkey: Vec<String>,
    pub(super) enc_c2s: Vec<String>,
    pub(super) enc_s2c: Vec<String>,
    #[allow(dead_code)]
    pub(super) mac_c2s: Vec<String>,
    #[allow(dead_code)]
    pub(super) mac_s2c: Vec<String>,
    pub(super) first_kex_packet_follows: bool,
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

pub(super) fn run_kex_stages(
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
