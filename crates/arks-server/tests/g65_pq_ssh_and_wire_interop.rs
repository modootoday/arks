#![forbid(unsafe_code)]
//! End-to-end loopback wire integration tests for Gate G65:
//! - Post-quantum `mlkem768x25519-sha256` hybrid KEX + `aes256-gcm (OpenSSH)` AEAD cipher
//! - Ed25519, OpenSSH CA v01 user cert, and FIDO2 (`sk-ssh-ed25519`, `sk-ecdsa-sha2-nistp256`) auth
//! - Automatic session rekeying (client-initiated & server-initiated preserving `session_id`)
//!   combined with small-window bidirectional `SSH_MSG_CHANNEL_WINDOW_ADJUST` flow control (>256 KiB)
//! - SSH `env` (`GIT_PROTOCOL=version=2`) Protocol v2 `ls-refs` & `fetch` over `git-upload-pack`
//! - `git-lfs-authenticate <repo> <upload|download>` JSON response and RBAC enforcement

use arks_object::{Commit, ObjectKind, RawObject, Signature as GitSig, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_protocol::{Packet, encode_packet, encode_text_line};
use arks_repo::Repository;
use arks_server::ssh_pq_crypto::{
    CIPHER_AES256_GCM_OPENSSH, FIDO_FLAG_USER_PRESENCE, KEX_MLKEM768X25519_SHA256,
    OpenSshAes256Gcm, build_sk_ecdsa_p256_public_blob, build_sk_ed25519_public_blob,
    build_sk_signed_message, build_test_ed25519_user_cert, client_finish_mlkem768x25519,
    client_init_mlkem768x25519, compute_mlkem768x25519_exchange_hash, derive_ssh_key_sha256,
    encode_ecdsa_p256_sig_inner, encode_hybrid_k_string, encode_ssh_string,
    set_rekey_bytes_override, verify_standard_ssh_signature,
};
use arks_server::{
    BasicAuthConfig, HttpRequest, ServeSshOptions, handle_smart_http_auth, spawn_loopback_ssh,
};
use arks_store::{ObjectFormat, ObjectStore};
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

static REKEY_OVERRIDE_LOCK: Mutex<()> = Mutex::new(());

struct RekeyOverrideGuard;

impl RekeyOverrideGuard {
    fn set(bytes: u64) -> Self {
        set_rekey_bytes_override(Some(bytes));
        Self
    }
}

impl Drop for RekeyOverrideGuard {
    fn drop(&mut self) {
        set_rekey_bytes_override(None);
    }
}

// ---------------------------------------------------------------------------
// Test fixture helpers (pure Rust, zero git/ssh-keygen subprocesses)
// ---------------------------------------------------------------------------

fn build_ed25519_pub_blob(sk: &SigningKey) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(encode_ssh_string(b"ssh-ed25519"));
    out.extend(encode_ssh_string(sk.verifying_key().as_bytes()));
    out
}

/// Write an unencrypted OpenSSH v1 Ed25519 private key PEM file for `arks_server::ssh_serve`.
fn write_openssh_ed25519_host_key(path: &Path, sk: &SigningKey) -> Vec<u8> {
    let pub_blob = build_ed25519_pub_blob(sk);
    let mut priv_block = Vec::new();
    let check: u32 = 0x1234_5678;
    priv_block.extend_from_slice(&check.to_be_bytes());
    priv_block.extend_from_slice(&check.to_be_bytes());
    priv_block.extend(encode_ssh_string(b"ssh-ed25519"));
    priv_block.extend(encode_ssh_string(sk.verifying_key().as_bytes()));
    let mut secret64 = Vec::with_capacity(64);
    secret64.extend_from_slice(&sk.to_bytes());
    secret64.extend_from_slice(sk.verifying_key().as_bytes());
    priv_block.extend(encode_ssh_string(&secret64));
    priv_block.extend(encode_ssh_string(b"test-host@arks"));
    let mut pad = 1u8;
    while priv_block.len() % 8 != 0 {
        priv_block.push(pad);
        pad = pad.wrapping_add(1);
    }

    let mut raw = Vec::new();
    raw.extend_from_slice(b"openssh-key-v1\0");
    raw.extend(encode_ssh_string(b"none"));
    raw.extend(encode_ssh_string(b"none"));
    raw.extend(encode_ssh_string(b""));
    raw.extend_from_slice(&1u32.to_be_bytes());
    raw.extend(encode_ssh_string(&pub_blob));
    raw.extend(encode_ssh_string(&priv_block));

    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
    let mut pem = String::from("-----BEGIN OPENSSH PRIVATE KEY-----\n");
    for chunk in b64.as_bytes().chunks(70) {
        pem.push_str(std::str::from_utf8(chunk).expect("ascii b64"));
        pem.push('\n');
    }
    pem.push_str("-----END OPENSSH PRIVATE KEY-----\n");
    std::fs::write(path, pem).expect("write host key");
    pub_blob
}

fn seed_bare_repo(git: &Path, blob_content: &[u8]) -> Oid {
    std::fs::create_dir_all(git.join("objects")).expect("objects");
    std::fs::create_dir_all(git.join("refs/heads")).expect("refs");
    std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(
        git.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
    )
    .expect("config");

    let mut repo = Repository::open(git).expect("open bare repo");
    let blob = RawObject::new(ObjectKind::Blob, blob_content.to_vec());
    let blob_oid = repo
        .store_mut()
        .put(ObjectFormat::Sha1, &blob)
        .expect("put blob");
    let tree = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: "payload.bin".into(),
        oid: blob_oid,
    }])
    .expect("tree");
    let tree_obj = RawObject::new(ObjectKind::Tree, tree.encode().expect("enc tree"));
    let tree_oid = repo
        .store_mut()
        .put(ObjectFormat::Sha1, &tree_obj)
        .expect("put tree");
    let sig = GitSig {
        name: "arks-test".into(),
        email: "arks-test@example.invalid".into(),
        timestamp: 1_750_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: Vec::new(),
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "g65 integration seed\n".into(),
    };
    let commit_obj = RawObject::new(ObjectKind::Commit, commit.encode().expect("enc commit"));
    let commit_oid = repo
        .store_mut()
        .put(ObjectFormat::Sha1, &commit_obj)
        .expect("put commit");
    repo.refs_mut()
        .update("refs/heads/main", &commit_oid, None)
        .expect("update main");
    commit_oid
}

fn generate_incompressible_bytes(len: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push((state & 0xff) as u8);
    }
    out
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs()
}

// ---------------------------------------------------------------------------
// Pure-Rust SSH test client (mlkem768x25519-sha256 + aes256-gcm (OpenSSH))
// ---------------------------------------------------------------------------

fn read_u32(buf: &[u8], off: &mut usize) -> u32 {
    let v = u32::from_be_bytes([buf[*off], buf[*off + 1], buf[*off + 2], buf[*off + 3]]);
    *off += 4;
    v
}

fn read_ssh_bytes(buf: &[u8], off: &mut usize) -> Vec<u8> {
    let len = read_u32(buf, off) as usize;
    let out = buf[*off..*off + len].to_vec();
    *off += len;
    out
}

fn write_cleartext_packet(stream: &mut TcpStream, payload: &[u8]) {
    let mut pad = 4usize;
    while !(4 + 1 + payload.len() + pad).is_multiple_of(8) {
        pad += 1;
    }
    let plen = (1 + payload.len() + pad) as u32;
    stream.write_all(&plen.to_be_bytes()).expect("write plen");
    stream.write_all(&[pad as u8]).expect("write padlen");
    stream.write_all(payload).expect("write payload");
    stream.write_all(&vec![0u8; pad]).expect("write pad");
    stream.flush().expect("flush cleartext");
}

fn read_cleartext_packet(stream: &mut TcpStream) -> Vec<u8> {
    let mut lenbuf = [0u8; 4];
    stream.read_exact(&mut lenbuf).expect("read plen");
    let plen = u32::from_be_bytes(lenbuf) as usize;
    let mut body = vec![0u8; plen];
    stream.read_exact(&mut body).expect("read body");
    let pad = body[0] as usize;
    body[1..body.len() - pad].to_vec()
}

fn read_id_line(stream: &mut TcpStream) -> String {
    let mut line = Vec::new();
    loop {
        let mut b = [0u8; 1];
        stream.read_exact(&mut b).expect("read id byte");
        line.push(b[0]);
        if b[0] == b'\n' {
            break;
        }
    }
    String::from_utf8_lossy(&line)
        .trim_end_matches(['\r', '\n'])
        .to_string()
}

fn build_client_kexinit(include_strict: bool) -> Vec<u8> {
    let mut p = Vec::new();
    p.push(20);
    p.extend_from_slice(&[0x55u8; 16]);
    let kex = if include_strict {
        format!(
            "{KEX_MLKEM768X25519_SHA256},{}",
            arks_server::ssh_pq_crypto::KEX_STRICT_CLIENT_OPENSSH
        )
    } else {
        KEX_MLKEM768X25519_SHA256.to_string()
    };
    p.extend(encode_ssh_string(kex.as_bytes()));
    p.extend(encode_ssh_string(b"ssh-ed25519"));
    p.extend(encode_ssh_string(CIPHER_AES256_GCM_OPENSSH.as_bytes()));
    p.extend(encode_ssh_string(CIPHER_AES256_GCM_OPENSSH.as_bytes()));
    p.extend(encode_ssh_string(b"hmac-sha2-256"));
    p.extend(encode_ssh_string(b"hmac-sha2-256"));
    p.extend(encode_ssh_string(b"none"));
    p.extend(encode_ssh_string(b"none"));
    p.extend(encode_ssh_string(b""));
    p.extend(encode_ssh_string(b""));
    p.push(0);
    p.extend_from_slice(&0u32.to_be_bytes());
    p
}

struct TestSshClient {
    stream: TcpStream,
    c2s: OpenSshAes256Gcm,
    s2c: OpenSshAes256Gcm,
    session_id: [u8; 32],
    client_id: String,
    server_id: String,
    expected_host_blob: Vec<u8>,
    rekey_count: u32,
}

impl TestSshClient {
    fn connect_mlkem_aes256gcm(addr: SocketAddr, expected_host_blob: Vec<u8>) -> Self {
        let mut stream = TcpStream::connect(addr).expect("connect ssh");
        stream.set_nodelay(true).expect("nodelay");
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .expect("read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(15)))
            .expect("write timeout");

        let client_id = "SSH-2.0-arks-g65-test-client".to_string();
        let server_id = read_id_line(&mut stream);
        assert!(
            server_id.starts_with("SSH-2.0-arks"),
            "unexpected server id: {server_id}"
        );
        stream
            .write_all(format!("{client_id}\r\n").as_bytes())
            .expect("write client id");
        stream.flush().expect("flush client id");

        let server_kexinit = read_cleartext_packet(&mut stream);
        assert_eq!(server_kexinit[0], 20, "expected server KEXINIT");
        let client_kexinit = build_client_kexinit(true);
        write_cleartext_packet(&mut stream, &client_kexinit);

        // ML-KEM-768 + X25519 hybrid KEX.
        let (state, c_init) = client_init_mlkem768x25519();
        let mut init_pkt = vec![30];
        init_pkt.extend(encode_ssh_string(&c_init));
        write_cleartext_packet(&mut stream, &init_pkt);

        let reply = read_cleartext_packet(&mut stream);
        assert_eq!(reply[0], 31, "expected SSH_MSG_KEX_HYBRID_REPLY");
        let mut off = 1usize;
        let host_blob = read_ssh_bytes(&reply, &mut off);
        let s_reply = read_ssh_bytes(&reply, &mut off);
        let host_sig = read_ssh_bytes(&reply, &mut off);
        assert_eq!(host_blob, expected_host_blob);

        let shared_k = client_finish_mlkem768x25519(state, &s_reply).expect("client finish kex");
        let exchange_hash = compute_mlkem768x25519_exchange_hash(
            client_id.as_bytes(),
            server_id.as_bytes(),
            &client_kexinit,
            &server_kexinit,
            &host_blob,
            &c_init,
            &s_reply,
            &shared_k,
        );
        verify_standard_ssh_signature(&host_blob, &exchange_hash, &host_sig)
            .expect("verify server host key signature over hybrid exchange hash");

        let srv_newkeys = read_cleartext_packet(&mut stream);
        assert_eq!(srv_newkeys, vec![21], "expected server NEWKEYS");
        write_cleartext_packet(&mut stream, &[21]);

        let encoded_k = encode_hybrid_k_string(&shared_k);
        let session_id = exchange_hash;
        let c2s_iv = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &session_id, b'A', 12);
        let s2c_iv = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &session_id, b'B', 12);
        let c2s_key = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &session_id, b'C', 32);
        let s2c_key = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &session_id, b'D', 32);

        let c2s = OpenSshAes256Gcm::new(&c2s_key, &c2s_iv).expect("c2s aes256-gcm");
        let s2c = OpenSshAes256Gcm::new(&s2c_key, &s2c_iv).expect("s2c aes256-gcm");

        let mut client = Self {
            stream,
            c2s,
            s2c,
            session_id,
            client_id,
            server_id,
            expected_host_blob,
            rekey_count: 0,
        };

        // Request ssh-userauth service.
        let mut svc_req = vec![5];
        svc_req.extend(encode_ssh_string(b"ssh-userauth"));
        client.send_packet(&svc_req);
        let svc_acc = client.recv_packet();
        assert_eq!(svc_acc[0], 6, "expected SSH_MSG_SERVICE_ACCEPT");
        client
    }

    fn send_packet(&mut self, payload: &[u8]) {
        self.c2s
            .write_packet(&mut self.stream, payload)
            .expect("send encrypted packet");
    }

    fn recv_raw(&mut self) -> Vec<u8> {
        self.s2c
            .open_packet(&mut self.stream)
            .expect("recv encrypted packet")
    }

    /// Receive the next application packet, transparently answering server-initiated
    /// `SSH_MSG_KEXINIT` (20) rekeys while preserving `self.session_id`.
    fn recv_packet(&mut self) -> Vec<u8> {
        loop {
            let pkt = self.recv_raw();
            if pkt.first().copied() == Some(20) {
                self.complete_rekey(pkt, None);
                continue;
            }
            return pkt;
        }
    }

    /// Client-initiated mid-session rekey over active `aes256-gcm (OpenSSH)` transport.
    fn initiate_client_rekey(&mut self) {
        let client_kexinit = build_client_kexinit(false);
        self.send_packet(&client_kexinit);
        let server_kexinit = loop {
            let pkt = self.recv_raw();
            if pkt.first().copied() == Some(20) {
                break pkt;
            }
        };
        self.complete_rekey(server_kexinit, Some(client_kexinit));
    }

    fn complete_rekey(&mut self, server_kexinit: Vec<u8>, already_sent: Option<Vec<u8>>) {
        let client_kexinit = match already_sent {
            Some(k) => k,
            None => {
                let k = build_client_kexinit(false);
                self.send_packet(&k);
                k
            }
        };
        let (state, c_init) = client_init_mlkem768x25519();
        let mut init_pkt = vec![30];
        init_pkt.extend(encode_ssh_string(&c_init));
        self.send_packet(&init_pkt);

        let reply = self.recv_raw();
        assert_eq!(reply[0], 31, "rekey expected SSH_MSG_KEX_HYBRID_REPLY");
        let mut off = 1usize;
        let host_blob = read_ssh_bytes(&reply, &mut off);
        let s_reply = read_ssh_bytes(&reply, &mut off);
        let host_sig = read_ssh_bytes(&reply, &mut off);
        assert_eq!(host_blob, self.expected_host_blob);

        let shared_k = client_finish_mlkem768x25519(state, &s_reply).expect("rekey finish");
        let exchange_hash = compute_mlkem768x25519_exchange_hash(
            self.client_id.as_bytes(),
            self.server_id.as_bytes(),
            &client_kexinit,
            &server_kexinit,
            &host_blob,
            &c_init,
            &s_reply,
            &shared_k,
        );
        verify_standard_ssh_signature(&host_blob, &exchange_hash, &host_sig)
            .expect("verify server host signature during rekey");

        let srv_newkeys = self.recv_raw();
        assert_eq!(srv_newkeys, vec![21], "rekey expected server NEWKEYS");
        self.send_packet(&[21]);

        let encoded_k = encode_hybrid_k_string(&shared_k);
        // CRITICAL RFC 4253 §9: use original self.session_id, NOT new exchange_hash!
        let c2s_iv = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &self.session_id, b'A', 12);
        let s2c_iv = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &self.session_id, b'B', 12);
        let c2s_key = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &self.session_id, b'C', 32);
        let s2c_key = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &self.session_id, b'D', 32);

        self.c2s = OpenSshAes256Gcm::new(&c2s_key, &c2s_iv).expect("new c2s");
        self.s2c = OpenSshAes256Gcm::new(&s2c_key, &s2c_iv).expect("new s2c");
        self.rekey_count += 1;
    }

    fn auth_publickey_query(&mut self, user: &str, alg: &str, pubkey_blob: &[u8]) -> bool {
        let mut req = vec![50];
        req.extend(encode_ssh_string(user.as_bytes()));
        req.extend(encode_ssh_string(b"ssh-connection"));
        req.extend(encode_ssh_string(b"publickey"));
        req.push(0); // query only
        req.extend(encode_ssh_string(alg.as_bytes()));
        req.extend(encode_ssh_string(pubkey_blob));
        self.send_packet(&req);
        let resp = self.recv_packet();
        resp.first().copied() == Some(60)
    }

    fn auth_publickey_signed<F>(
        &mut self,
        user: &str,
        alg: &str,
        pubkey_blob: &[u8],
        sign_fn: F,
    ) -> bool
    where
        F: FnOnce(&[u8]) -> Vec<u8>,
    {
        let mut req = vec![50];
        req.extend(encode_ssh_string(user.as_bytes()));
        req.extend(encode_ssh_string(b"ssh-connection"));
        req.extend(encode_ssh_string(b"publickey"));
        req.push(1); // signed
        req.extend(encode_ssh_string(alg.as_bytes()));
        req.extend(encode_ssh_string(pubkey_blob));

        let mut challenge = encode_ssh_string(&self.session_id);
        challenge.extend_from_slice(&req);
        let sig_blob = sign_fn(&challenge);
        req.extend(encode_ssh_string(&sig_blob));
        self.send_packet(&req);
        let resp = self.recv_packet();
        resp.first().copied() == Some(52)
    }

    fn open_session_channel(&mut self, initial_window: u32, max_packet: u32) -> (u32, u32) {
        let mut open = vec![90];
        open.extend(encode_ssh_string(b"session"));
        open.extend_from_slice(&0u32.to_be_bytes()); // client channel 0
        open.extend_from_slice(&initial_window.to_be_bytes());
        open.extend_from_slice(&max_packet.to_be_bytes());
        self.send_packet(&open);
        let conf = self.recv_packet();
        assert_eq!(conf[0], 91, "expected CHANNEL_OPEN_CONFIRMATION");
        let mut off = 1usize;
        let _recip = read_u32(&conf, &mut off);
        let server_chan = read_u32(&conf, &mut off);
        let server_win = read_u32(&conf, &mut off);
        (server_chan, server_win)
    }

    fn send_env(&mut self, server_chan: u32, name: &str, value: &str) {
        let mut req = vec![98];
        req.extend_from_slice(&server_chan.to_be_bytes());
        req.extend(encode_ssh_string(b"env"));
        req.push(1); // want_reply = true
        req.extend(encode_ssh_string(name.as_bytes()));
        req.extend(encode_ssh_string(value.as_bytes()));
        self.send_packet(&req);
        let resp = self.recv_packet();
        assert_eq!(resp[0], 99, "expected CHANNEL_SUCCESS for env");
    }

    fn send_exec(&mut self, server_chan: u32, cmd: &str) {
        let mut req = vec![98];
        req.extend_from_slice(&server_chan.to_be_bytes());
        req.extend(encode_ssh_string(b"exec"));
        req.push(1);
        req.extend(encode_ssh_string(cmd.as_bytes()));
        self.send_packet(&req);
        let resp = self.recv_packet();
        assert_eq!(resp[0], 99, "expected CHANNEL_SUCCESS for exec");
    }

    fn send_channel_data(&mut self, server_chan: u32, data: &[u8]) {
        let mut pkt = vec![94];
        pkt.extend_from_slice(&server_chan.to_be_bytes());
        pkt.extend(encode_ssh_string(data));
        self.send_packet(&pkt);
    }

    fn send_channel_eof(&mut self, server_chan: u32) {
        let mut pkt = vec![96];
        pkt.extend_from_slice(&server_chan.to_be_bytes());
        self.send_packet(&pkt);
    }

    fn send_window_adjust(&mut self, server_chan: u32, bytes_to_add: u32) {
        let mut pkt = vec![93];
        pkt.extend_from_slice(&server_chan.to_be_bytes());
        pkt.extend_from_slice(&bytes_to_add.to_be_bytes());
        self.send_packet(&pkt);
    }

    fn read_stdout_until_exit(
        &mut self,
        server_chan: u32,
        mut remaining_window: u32,
        refill_chunk: u32,
        max_packet: usize,
    ) -> (Vec<u8>, u32, u32) {
        let mut stdout = Vec::new();
        let mut exit_code = u32::MAX;
        let mut window_adjusts_sent = 0u32;

        loop {
            let pkt = self.recv_packet();
            match pkt.first().copied() {
                Some(94) => {
                    let mut off = 1usize;
                    let _chan = read_u32(&pkt, &mut off);
                    let data = read_ssh_bytes(&pkt, &mut off);
                    assert!(
                        data.len() <= max_packet,
                        "server exceeded peer max_packet ({} > {})",
                        data.len(),
                        max_packet
                    );
                    assert!(
                        (data.len() as u32) <= remaining_window,
                        "server violated peer RFC 4254 window ({} > {})",
                        data.len(),
                        remaining_window
                    );
                    remaining_window -= data.len() as u32;
                    stdout.extend_from_slice(&data);
                    if remaining_window < refill_chunk / 2 {
                        self.send_window_adjust(server_chan, refill_chunk);
                        remaining_window += refill_chunk;
                        window_adjusts_sent += 1;
                    }
                }
                Some(95) => {
                    // stderr extended data also consumes window.
                    let mut off = 1usize;
                    let _chan = read_u32(&pkt, &mut off);
                    let _dtype = read_u32(&pkt, &mut off);
                    let data = read_ssh_bytes(&pkt, &mut off);
                    remaining_window = remaining_window.saturating_sub(data.len() as u32);
                }
                Some(98) => {
                    let mut off = 1usize;
                    let _chan = read_u32(&pkt, &mut off);
                    let req = read_ssh_bytes(&pkt, &mut off);
                    off += 1; // want_reply
                    if req.as_slice() == b"exit-status" {
                        exit_code = read_u32(&pkt, &mut off);
                    }
                }
                Some(97) => {
                    // CHANNEL_CLOSE
                    let mut close_ack = vec![97];
                    close_ack.extend_from_slice(&server_chan.to_be_bytes());
                    self.send_packet(&close_ack);
                    break;
                }
                Some(96) | Some(93) | Some(2) | Some(4) => {}
                other => panic!("unexpected SSH channel msg: {other:?}"),
            }
        }
        (stdout, exit_code, window_adjusts_sent)
    }

    fn read_until_flush(&mut self, server_chan: u32, remaining_window: &mut u32) -> Vec<u8> {
        let mut buf = Vec::new();
        loop {
            let pkt = self.recv_packet();
            if pkt.first().copied() == Some(94) {
                let mut off = 1usize;
                let _chan = read_u32(&pkt, &mut off);
                let data = read_ssh_bytes(&pkt, &mut off);
                *remaining_window = remaining_window.saturating_sub(data.len() as u32);
                buf.extend_from_slice(&data);
                if *remaining_window < 32_768 {
                    self.send_window_adjust(server_chan, 65_536);
                    *remaining_window += 65_536;
                }
                if buf.ends_with(b"0000") {
                    break;
                }
            }
        }
        buf
    }
}

type SpawnedSshServer = (
    TempDir,
    SocketAddr,
    Vec<u8>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    std::thread::JoinHandle<Result<(), arks_server::ServerError>>,
);

fn spawn_test_ssh_server(
    repo_or_root: PathBuf,
    host_sk: &SigningKey,
    authorized_keys_content: &str,
) -> SpawnedSshServer {
    let cfg_dir = TempDir::new().expect("cfg tempdir");
    let host_key_path = cfg_dir.path().join("host_ed25519");
    let ak_path = cfg_dir.path().join("authorized_keys");
    let host_blob = write_openssh_ed25519_host_key(&host_key_path, host_sk);
    std::fs::write(&ak_path, authorized_keys_content).expect("write authorized_keys");

    let opts = ServeSshOptions {
        listen: "127.0.0.1:0".parse().expect("loopback addr"),
        path: repo_or_root,
        host_key: host_key_path,
        authorized_keys: ak_path,
        rebind_desired: None,
    };
    let (addr, stop, handle) = spawn_loopback_ssh(opts).expect("spawn loopback ssh");
    (cfg_dir, addr, host_blob, stop, handle)
}

// ---------------------------------------------------------------------------
// Integration Tests
// ---------------------------------------------------------------------------

#[test]
fn mlkem768x25519_aes256gcm_ed25519_and_git_upload_pack_v1_and_v2() {
    let repo_dir = TempDir::new().expect("repo dir");
    let commit_oid = seed_bare_repo(repo_dir.path(), b"hello post-quantum ssh\n");

    let host_sk = SigningKey::from_bytes(&[0x10u8; 32]);
    let user_sk = SigningKey::from_bytes(&[0x20u8; 32]);
    let user_pub_blob = build_ed25519_pub_blob(&user_sk);
    let user_b64 = base64::engine::general_purpose::STANDARD.encode(&user_pub_blob);
    let ak = format!("ssh-ed25519 {user_b64} alice@example.invalid\n");

    let (_cfg, addr, host_blob, stop, handle) =
        spawn_test_ssh_server(repo_dir.path().to_path_buf(), &host_sk, &ak);

    // 1. Protocol v1 git-upload-pack over mlkem768x25519-sha256 + aes256-gcm (OpenSSH).
    {
        let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob.clone());
        assert!(client.auth_publickey_query("alice", "ssh-ed25519", &user_pub_blob));
        assert!(client.auth_publickey_signed(
            "alice",
            "ssh-ed25519",
            &user_pub_blob,
            |challenge| {
                let sig = user_sk.sign(challenge);
                let mut out = Vec::new();
                out.extend(encode_ssh_string(b"ssh-ed25519"));
                out.extend(encode_ssh_string(&sig.to_bytes()));
                out
            }
        ));

        let mut win = 256 * 1024u32;
        let (srv_chan, _) = client.open_session_channel(win, 16_384);
        client.send_exec(srv_chan, "git-upload-pack '.'");

        let ad = client.read_until_flush(srv_chan, &mut win);
        let ad_text = String::from_utf8_lossy(&ad);
        assert!(ad_text.contains(&commit_oid.to_hex()), "v1 ad: {ad_text}");
        assert!(ad_text.contains("refs/heads/main"), "v1 ad: {ad_text}");

        let mut req = Vec::new();
        req.extend(
            encode_text_line(&format!("want {} side-band-64k", commit_oid.to_hex())).expect("want"),
        );
        req.extend(encode_packet(&Packet::Flush).expect("flush"));
        req.extend(encode_text_line("done").expect("done"));
        client.send_channel_data(srv_chan, &req);
        client.send_channel_eof(srv_chan);

        let (stdout, exit_code, _) = client.read_stdout_until_exit(srv_chan, win, 65_536, 16_384);
        assert_eq!(exit_code, 0);
        assert!(
            stdout.windows(4).any(|w| w == b"PACK"),
            "expected PACK header in v1 upload-pack response"
        );
    }

    // 2. Protocol v2 via SSH `env` (GIT_PROTOCOL=version=2) -> ls-refs + fetch.
    {
        let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob);
        assert!(client.auth_publickey_signed(
            "alice",
            "ssh-ed25519",
            &user_pub_blob,
            |challenge| {
                let sig = user_sk.sign(challenge);
                let mut out = Vec::new();
                out.extend(encode_ssh_string(b"ssh-ed25519"));
                out.extend(encode_ssh_string(&sig.to_bytes()));
                out
            }
        ));

        let mut win = 256 * 1024u32;
        let (srv_chan, _) = client.open_session_channel(win, 16_384);
        client.send_env(srv_chan, "GIT_PROTOCOL", "version=2");
        client.send_exec(srv_chan, "git-upload-pack '.'");

        let ad = client.read_until_flush(srv_chan, &mut win);
        let ad_text = String::from_utf8_lossy(&ad);
        assert!(ad_text.contains("version 2"), "v2 ad: {ad_text}");
        assert!(ad_text.contains("ls-refs"), "v2 ad: {ad_text}");
        assert!(ad_text.contains("fetch="), "v2 ad: {ad_text}");

        // Send command=ls-refs.
        let mut ls_req = Vec::new();
        ls_req.extend(encode_text_line("command=ls-refs").expect("ls-refs"));
        ls_req.extend(encode_packet(&Packet::Delim).expect("delim"));
        ls_req.extend(encode_text_line("symrefs").expect("symrefs"));
        ls_req.extend(encode_packet(&Packet::Flush).expect("flush"));
        client.send_channel_data(srv_chan, &ls_req);

        let refs_resp = client.read_until_flush(srv_chan, &mut win);
        let refs_text = String::from_utf8_lossy(&refs_resp);
        assert!(
            refs_text.contains(&commit_oid.to_hex()),
            "v2 ls-refs: {refs_text}"
        );
        assert!(
            refs_text.contains("refs/heads/main"),
            "v2 ls-refs: {refs_text}"
        );

        // Send command=fetch with want + done.
        let mut fetch_req = Vec::new();
        fetch_req.extend(encode_text_line("command=fetch").expect("fetch"));
        fetch_req.extend(encode_packet(&Packet::Delim).expect("delim"));
        fetch_req.extend(encode_text_line(&format!("want {}", commit_oid.to_hex())).expect("want"));
        fetch_req.extend(encode_text_line("done").expect("done"));
        fetch_req.extend(encode_packet(&Packet::Flush).expect("flush"));
        // Follow with empty flush to terminate stateful v2 command loop cleanly.
        fetch_req.extend(encode_packet(&Packet::Flush).expect("empty flush"));
        client.send_channel_data(srv_chan, &fetch_req);
        client.send_channel_eof(srv_chan);

        let (stdout, exit_code, _) = client.read_stdout_until_exit(srv_chan, win, 65_536, 16_384);
        assert_eq!(exit_code, 0);
        let text = String::from_utf8_lossy(&stdout);
        assert!(text.contains("packfile"), "expected v2 packfile section");
        assert!(
            stdout.windows(4).any(|w| w == b"PACK"),
            "expected PACK bytes in v2 fetch response"
        );
    }

    stop.store(true, Ordering::SeqCst);
    handle.join().expect("join").expect("server exit ok");
}

#[test]
fn openssh_user_cert_v01_auth_over_mlkem_aes256gcm() {
    let repo_dir = TempDir::new().expect("repo dir");
    let _oid = seed_bare_repo(repo_dir.path(), b"cert auth repo\n");

    let host_sk = SigningKey::from_bytes(&[0x31u8; 32]);
    let ca_sk = SigningKey::from_bytes(&[0x32u8; 32]);
    let user_sk = SigningKey::from_bytes(&[0x33u8; 32]);

    let ca_pub_blob = build_ed25519_pub_blob(&ca_sk);
    let ca_b64 = base64::engine::general_purpose::STANDARD.encode(&ca_pub_blob);
    let ak = format!("@cert-authority * ssh-ed25519 {ca_b64} test-ca@example.invalid\n");

    let (_cfg, addr, host_blob, stop, handle) =
        spawn_test_ssh_server(repo_dir.path().to_path_buf(), &host_sk, &ak);

    let now = now_unix();
    let valid_cert = build_test_ed25519_user_cert(
        user_sk.verifying_key().as_bytes(),
        &ca_sk,
        42,
        "certuser@arks",
        &["certuser"],
        now.saturating_sub(60),
        now + 3600,
        &[],
        &[],
    );

    // 1. Valid CA-signed user certificate authenticates and executes `true`.
    {
        let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob.clone());
        assert!(client.auth_publickey_query(
            "certuser",
            arks_server::ssh_pq_crypto::CERT_ED25519_V01_OPENSSH,
            &valid_cert
        ));
        assert!(client.auth_publickey_signed(
            "certuser",
            arks_server::ssh_pq_crypto::CERT_ED25519_V01_OPENSSH,
            &valid_cert,
            |challenge| {
                let sig = user_sk.sign(challenge);
                let mut out = Vec::new();
                out.extend(encode_ssh_string(b"ssh-ed25519"));
                out.extend(encode_ssh_string(&sig.to_bytes()));
                out
            }
        ));
        let (srv_chan, _) = client.open_session_channel(65_536, 16_384);
        client.send_exec(srv_chan, "true");
        let (_, exit_code, _) = client.read_stdout_until_exit(srv_chan, 65_536, 65_536, 16_384);
        assert_eq!(exit_code, 0);
    }

    // 2. Wrong principal rejected.
    {
        let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob.clone());
        assert!(!client.auth_publickey_signed(
            "wronguser",
            arks_server::ssh_pq_crypto::CERT_ED25519_V01_OPENSSH,
            &valid_cert,
            |challenge| {
                let sig = user_sk.sign(challenge);
                let mut out = Vec::new();
                out.extend(encode_ssh_string(b"ssh-ed25519"));
                out.extend(encode_ssh_string(&sig.to_bytes()));
                out
            }
        ));
    }

    // 3. Expired certificate rejected.
    {
        let expired_cert = build_test_ed25519_user_cert(
            user_sk.verifying_key().as_bytes(),
            &ca_sk,
            43,
            "expired@arks",
            &["certuser"],
            1_000,
            2_000,
            &[],
            &[],
        );
        let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob);
        assert!(!client.auth_publickey_query(
            "certuser",
            arks_server::ssh_pq_crypto::CERT_ED25519_V01_OPENSSH,
            &expired_cert
        ));
    }

    stop.store(true, Ordering::SeqCst);
    handle.join().expect("join").expect("server exit ok");
}

#[test]
fn fido2_sk_ed25519_and_sk_ecdsa_p256_wire_auth() {
    let repo_dir = TempDir::new().expect("repo dir");
    let _oid = seed_bare_repo(repo_dir.path(), b"fido2 auth repo\n");

    let host_sk = SigningKey::from_bytes(&[0x41u8; 32]);
    let sk_ed = SigningKey::from_bytes(&[0x42u8; 32]);
    let sk_ed_blob = build_sk_ed25519_public_blob(sk_ed.verifying_key().as_bytes(), "ssh:");

    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .expect("generate p256");
    let p256_kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
        .expect("p256 kp");
    let q_bytes: [u8; 65] = p256_kp.public_key().as_ref().try_into().expect("65B Q");
    let sk_p256_blob = build_sk_ecdsa_p256_public_blob(&q_bytes, "ssh:");

    let ak = format!(
        "{} {} fido-ed@example.invalid\n\
         {} {} fido-p256@example.invalid\n",
        arks_server::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH,
        base64::engine::general_purpose::STANDARD.encode(&sk_ed_blob),
        arks_server::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH,
        base64::engine::general_purpose::STANDARD.encode(&sk_p256_blob),
    );

    let (_cfg, addr, host_blob, stop, handle) =
        spawn_test_ssh_server(repo_dir.path().to_path_buf(), &host_sk, &ak);

    // 1. sk-ssh-ed25519 (OpenSSH) valid wire auth.
    {
        let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob.clone());
        assert!(client.auth_publickey_query(
            "fido",
            arks_server::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH,
            &sk_ed_blob
        ));
        assert!(client.auth_publickey_signed(
            "fido",
            arks_server::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH,
            &sk_ed_blob,
            |challenge| {
                let msg = build_sk_signed_message("ssh:", FIDO_FLAG_USER_PRESENCE, 10, challenge);
                let sig = sk_ed.sign(&msg);
                let mut out = Vec::new();
                out.extend(encode_ssh_string(
                    arks_server::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH.as_bytes(),
                ));
                out.extend(encode_ssh_string(&sig.to_bytes()));
                out.push(FIDO_FLAG_USER_PRESENCE);
                out.extend_from_slice(&10u32.to_be_bytes());
                out
            }
        ));
        let (srv_chan, _) = client.open_session_channel(65_536, 16_384);
        client.send_exec(srv_chan, "true");
        let (_, exit_code, _) = client.read_stdout_until_exit(srv_chan, 65_536, 65_536, 16_384);
        assert_eq!(exit_code, 0);
    }

    // 2. sk-ssh-ed25519 (OpenSSH) rejected when user-presence bit (0x01) is absent.
    {
        let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob.clone());
        assert!(!client.auth_publickey_signed(
            "fido",
            arks_server::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH,
            &sk_ed_blob,
            |challenge| {
                let msg = build_sk_signed_message("ssh:", 0x00, 11, challenge);
                let sig = sk_ed.sign(&msg);
                let mut out = Vec::new();
                out.extend(encode_ssh_string(
                    arks_server::ssh_pq_crypto::KEY_SK_ED25519_OPENSSH.as_bytes(),
                ));
                out.extend(encode_ssh_string(&sig.to_bytes()));
                out.push(0x00);
                out.extend_from_slice(&11u32.to_be_bytes());
                out
            }
        ));
    }

    // 3. sk-ecdsa-sha2-nistp256 (OpenSSH) valid wire auth.
    {
        let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob);
        assert!(client.auth_publickey_query(
            "fido",
            arks_server::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH,
            &sk_p256_blob
        ));
        assert!(client.auth_publickey_signed(
            "fido",
            arks_server::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH,
            &sk_p256_blob,
            |challenge| {
                let msg = build_sk_signed_message("ssh:", FIDO_FLAG_USER_PRESENCE, 25, challenge);
                let sig = p256_kp.sign(&rng, &msg).expect("p256 sign");
                let rs: [u8; 64] = sig.as_ref().try_into().expect("64B rs");
                let inner = encode_ecdsa_p256_sig_inner(&rs);
                let mut out = Vec::new();
                out.extend(encode_ssh_string(
                    arks_server::ssh_pq_crypto::KEY_SK_ECDSA_P256_OPENSSH.as_bytes(),
                ));
                out.extend(encode_ssh_string(&inner));
                out.push(FIDO_FLAG_USER_PRESENCE);
                out.extend_from_slice(&25u32.to_be_bytes());
                out
            }
        ));
        let (srv_chan, _) = client.open_session_channel(65_536, 16_384);
        client.send_exec(srv_chan, "true");
        let (_, exit_code, _) = client.read_stdout_until_exit(srv_chan, 65_536, 65_536, 16_384);
        assert_eq!(exit_code, 0);
    }

    stop.store(true, Ordering::SeqCst);
    handle.join().expect("join").expect("server exit ok");
}

#[test]
fn large_transfer_automatic_rekey_and_small_window_adjust() {
    let _lock = REKEY_OVERRIDE_LOCK.lock().expect("rekey lock");
    let _guard = RekeyOverrideGuard::set(65_536);

    let repo_dir = TempDir::new().expect("repo dir");
    // >300 KiB incompressible blob guarantees >256 KiB pack over SSH channel.
    let big_blob = generate_incompressible_bytes(320 * 1024);
    let commit_oid = seed_bare_repo(repo_dir.path(), &big_blob);

    let host_sk = SigningKey::from_bytes(&[0x51u8; 32]);
    let user_sk = SigningKey::from_bytes(&[0x52u8; 32]);
    let user_pub_blob = build_ed25519_pub_blob(&user_sk);
    let user_b64 = base64::engine::general_purpose::STANDARD.encode(&user_pub_blob);
    let ak = format!("ssh-ed25519 {user_b64} rekey@example.invalid\n");

    let (_cfg, addr, host_blob, stop, handle) =
        spawn_test_ssh_server(repo_dir.path().to_path_buf(), &host_sk, &ak);

    let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob);
    assert!(
        client.auth_publickey_signed("rekey", "ssh-ed25519", &user_pub_blob, |challenge| {
            let sig = user_sk.sign(challenge);
            let mut out = Vec::new();
            out.extend(encode_ssh_string(b"ssh-ed25519"));
            out.extend(encode_ssh_string(&sig.to_bytes()));
            out
        })
    );

    // Prove peer-initiated mid-session rekey preserves session_id and works cleanly.
    client.initiate_client_rekey();
    assert_eq!(client.rekey_count, 1);

    // Open session channel with small 32 KiB peer window and 8 KiB max_packet.
    let initial_win = 32_768u32;
    let max_pkt = 8_192usize;
    let (srv_chan, _) = client.open_session_channel(initial_win, max_pkt as u32);
    client.send_exec(srv_chan, "git-upload-pack '.'");

    let mut win = initial_win;
    let ad = client.read_until_flush(srv_chan, &mut win);
    assert!(String::from_utf8_lossy(&ad).contains(&commit_oid.to_hex()));

    let mut req = Vec::new();
    req.extend(
        encode_text_line(&format!("want {} side-band-64k", commit_oid.to_hex())).expect("want"),
    );
    req.extend(encode_packet(&Packet::Flush).expect("flush"));
    req.extend(encode_text_line("done").expect("done"));
    client.send_channel_data(srv_chan, &req);
    client.send_channel_eof(srv_chan);

    let (stdout, exit_code, window_adjusts) =
        client.read_stdout_until_exit(srv_chan, win, 32_768, max_pkt);
    assert_eq!(exit_code, 0);
    assert!(
        stdout.len() > 256 * 1024,
        "expected >256 KiB pack transfer, got {} bytes",
        stdout.len()
    );
    assert!(stdout.windows(4).any(|w| w == b"PACK"));
    assert!(
        window_adjusts >= 8,
        "expected >=8 WINDOW_ADJUST refills for 32 KiB window, got {window_adjusts}"
    );
    assert!(
        client.rekey_count >= 3,
        "expected >=3 total rekeys (1 client + >=2 server-initiated at 64 KiB threshold), got {}",
        client.rekey_count
    );

    stop.store(true, Ordering::SeqCst);
    handle.join().expect("join").expect("server exit ok");
}

#[test]
fn git_lfs_authenticate_upload_download_and_rbac() {
    let root_dir = TempDir::new().expect("root dir");
    let demo_repo = root_dir.path().join("demo.git");
    let _oid = seed_bare_repo(&demo_repo, b"lfs repo\n");

    let host_sk = SigningKey::from_bytes(&[0x61u8; 32]);
    let admin_sk = SigningKey::from_bytes(&[0x62u8; 32]);
    let reader_sk = SigningKey::from_bytes(&[0x63u8; 32]);
    let admin_blob = build_ed25519_pub_blob(&admin_sk);
    let reader_blob = build_ed25519_pub_blob(&reader_sk);
    let admin_b64 = base64::engine::general_purpose::STANDARD.encode(&admin_blob);
    let reader_b64 = base64::engine::general_purpose::STANDARD.encode(&reader_blob);

    // Configure private ForgeStore with admin + reader collaborator to verify LFS RBAC parity.
    arks_server::web_ui::store::ForgeStore::update(&demo_repo, |store| {
        store.visibility = "private".into();
        store.users.push(arks_server::web_ui::store::UserAccount {
            username: "admin".into(),
            password_hash: "x".into(),
            role: "admin".into(),
            ssh_keys: vec![arks_server::web_ui::store::SshKeyRecord {
                title: "admin-key".into(),
                public_key: format!("ssh-ed25519 {admin_b64} admin@example.invalid"),
                added_at: 1,
                fingerprint: String::new(),
            }],
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.users.push(arks_server::web_ui::store::UserAccount {
            username: "reader".into(),
            password_hash: "x".into(),
            role: "reader".into(),
            ssh_keys: vec![arks_server::web_ui::store::SshKeyRecord {
                title: "reader-key".into(),
                public_key: format!("ssh-ed25519 {reader_b64} reader@example.invalid"),
                added_at: 1,
                fingerprint: String::new(),
            }],
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.collaborators.push("reader".into());
    })
    .expect("update forge store");

    let ak = format!(
        "# admin (admin-key)\nssh-ed25519 {admin_b64} admin@example.invalid\n\
         # reader (reader-key)\nssh-ed25519 {reader_b64} reader@example.invalid\n"
    );

    let (_cfg, addr, host_blob, stop, handle) =
        spawn_test_ssh_server(root_dir.path().to_path_buf(), &host_sk, &ak);

    let run_lfs_auth = |sk: &SigningKey, blob: &[u8], cmd: &str| -> (Vec<u8>, u32) {
        let mut client = TestSshClient::connect_mlkem_aes256gcm(addr, host_blob.clone());
        assert!(
            client.auth_publickey_signed("git", "ssh-ed25519", blob, |challenge| {
                let sig = sk.sign(challenge);
                let mut out = Vec::new();
                out.extend(encode_ssh_string(b"ssh-ed25519"));
                out.extend(encode_ssh_string(&sig.to_bytes()));
                out
            })
        );
        let (srv_chan, _) = client.open_session_channel(65_536, 16_384);
        client.send_exec(srv_chan, cmd);
        let (stdout, exit_code, _) =
            client.read_stdout_until_exit(srv_chan, 65_536, 65_536, 16_384);
        (stdout, exit_code)
    };

    // Admin succeeds for both download and upload; capture issued Bearer tokens.
    let mut admin_download_auth = String::new();
    let mut admin_upload_auth = String::new();
    for op in ["download", "upload"] {
        let (stdout, exit_code) = run_lfs_auth(
            &admin_sk,
            &admin_blob,
            &format!("git-lfs-authenticate '/demo.git' {op}"),
        );
        assert_eq!(exit_code, 0, "admin lfs {op} must succeed");
        let parsed: serde_json::Value =
            serde_json::from_slice(&stdout).expect("valid git-lfs-authenticate JSON");
        let href = parsed["href"].as_str().expect("href string");
        assert!(
            href.ends_with("/demo.git/info/lfs"),
            "unexpected href: {href}"
        );
        let auth = parsed["header"]["Authorization"]
            .as_str()
            .expect("Authorization header");
        assert!(
            auth.starts_with("Bearer arks_lfs_"),
            "unexpected auth: {auth}"
        );
        assert_eq!(parsed["expires_in"].as_u64(), Some(3600));
        if op == "download" {
            admin_download_auth = auth.to_string();
        } else {
            admin_upload_auth = auth.to_string();
        }
    }

    // End-to-end HTTP verification on auth-protected repo (`handle_smart_http_auth` ->
    // `handle_smart_http_auth_opts`): upload token accepted for upload/PUT/verify,
    // download token strictly read-only (401 on upload/PUT/verify, 200 on download/GET),
    // and repo-scoped (401 on a different repo).
    {
        let mut demo = Repository::open(&demo_repo).expect("open demo repo");
        let other_repo_dir = root_dir.path().join("other.git");
        let _other_oid = seed_bare_repo(&other_repo_dir, b"other repo\n");
        let mut other = Repository::open(&other_repo_dir).expect("open other repo");
        let basic_cfg = BasicAuthConfig::single("http-admin", "http-secret");

        let payload = b"g65-ssh-lfs-e2e-payload".to_vec();
        let digest = Sha256::digest(&payload);
        let mut lfs_oid = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut lfs_oid, "{b:02x}");
        }
        let batch_upload_body = serde_json::json!({
            "operation": "upload",
            "objects": [{ "oid": lfs_oid, "size": payload.len() }]
        })
        .to_string()
        .into_bytes();
        let batch_download_body = serde_json::json!({
            "operation": "download",
            "objects": [{ "oid": lfs_oid, "size": payload.len() }]
        })
        .to_string()
        .into_bytes();

        // Missing auth rejected with 401.
        let unauth_req = HttpRequest::new(
            "POST",
            "/demo.git/info/lfs/objects/batch",
            "",
            batch_upload_body.clone(),
        );
        let unauth_resp =
            handle_smart_http_auth(&mut demo, &unauth_req, Some(&basic_cfg)).expect("unauth");
        assert_eq!(unauth_resp.status, 401);

        // Upload-scoped SSH LFS Bearer token ACCEPTED for batch upload, PUT, and verify.
        let mut ul_batch_req = HttpRequest::new(
            "POST",
            "/demo.git/info/lfs/objects/batch",
            "",
            batch_upload_body.clone(),
        );
        ul_batch_req.authorization = Some(admin_upload_auth.clone());
        let ul_batch_resp =
            handle_smart_http_auth(&mut demo, &ul_batch_req, Some(&basic_cfg)).expect("ul batch");
        assert_eq!(
            ul_batch_resp.status, 200,
            "upload-scoped SSH LFS Bearer token must be accepted on batch upload"
        );

        let mut ul_put_req = HttpRequest::new(
            "PUT",
            format!("/demo.git/info/lfs/objects/{lfs_oid}"),
            "",
            payload.clone(),
        );
        ul_put_req.authorization = Some(admin_upload_auth.clone());
        let ul_put_resp =
            handle_smart_http_auth(&mut demo, &ul_put_req, Some(&basic_cfg)).expect("ul put");
        assert_eq!(ul_put_resp.status, 200);

        let verify_body = serde_json::json!({ "oid": lfs_oid, "size": payload.len() })
            .to_string()
            .into_bytes();
        let mut ul_verify_req =
            HttpRequest::new("POST", "/demo.git/info/lfs/verify", "", verify_body.clone());
        ul_verify_req.authorization = Some(admin_upload_auth.clone());
        let ul_verify_resp =
            handle_smart_http_auth(&mut demo, &ul_verify_req, Some(&basic_cfg)).expect("ul verify");
        assert_eq!(ul_verify_resp.status, 200);

        // Download-scoped SSH LFS Bearer token MUST be REJECTED (401) for upload, PUT, verify.
        let mut dl_on_ul_req = HttpRequest::new(
            "POST",
            "/demo.git/info/lfs/objects/batch",
            "",
            batch_upload_body.clone(),
        );
        dl_on_ul_req.authorization = Some(admin_download_auth.clone());
        let dl_on_ul_resp =
            handle_smart_http_auth(&mut demo, &dl_on_ul_req, Some(&basic_cfg)).expect("dl on ul");
        assert_eq!(
            dl_on_ul_resp.status, 401,
            "download-scoped SSH LFS Bearer token must be rejected for batch upload"
        );

        let mut dl_on_put_req = HttpRequest::new(
            "PUT",
            format!("/demo.git/info/lfs/objects/{lfs_oid}"),
            "",
            payload.clone(),
        );
        dl_on_put_req.authorization = Some(admin_download_auth.clone());
        assert_eq!(
            handle_smart_http_auth(&mut demo, &dl_on_put_req, Some(&basic_cfg))
                .expect("dl put")
                .status,
            401
        );

        let mut dl_on_verify_req =
            HttpRequest::new("POST", "/demo.git/info/lfs/verify", "", verify_body);
        dl_on_verify_req.authorization = Some(admin_download_auth.clone());
        assert_eq!(
            handle_smart_http_auth(&mut demo, &dl_on_verify_req, Some(&basic_cfg))
                .expect("dl verify")
                .status,
            401
        );

        // Download-scoped token ACCEPTED for download batch and GET object.
        let mut dl_batch_req = HttpRequest::new(
            "POST",
            "/demo.git/info/lfs/objects/batch",
            "",
            batch_download_body,
        );
        dl_batch_req.authorization = Some(admin_download_auth.clone());
        assert_eq!(
            handle_smart_http_auth(&mut demo, &dl_batch_req, Some(&basic_cfg))
                .expect("dl batch")
                .status,
            200
        );

        let mut dl_get_req = HttpRequest::new(
            "GET",
            format!("/demo.git/info/lfs/objects/{lfs_oid}"),
            "",
            Vec::new(),
        );
        dl_get_req.authorization = Some(admin_download_auth.clone());
        let dl_get_resp =
            handle_smart_http_auth(&mut demo, &dl_get_req, Some(&basic_cfg)).expect("dl get");
        assert_eq!(dl_get_resp.status, 200);
        assert_eq!(dl_get_resp.body, payload);

        // Token scoped to demo.git MUST be REJECTED (401) on other.git.
        let mut cross_repo_req = HttpRequest::new(
            "POST",
            "/other.git/info/lfs/objects/batch",
            "",
            batch_upload_body,
        );
        cross_repo_req.authorization = Some(admin_upload_auth);
        assert_eq!(
            handle_smart_http_auth(&mut other, &cross_repo_req, Some(&basic_cfg))
                .expect("cross repo")
                .status,
            401
        );
    }

    // Reader collaborator is permitted `download` but denied `upload`.
    let (dl_out, dl_rc) = run_lfs_auth(
        &reader_sk,
        &reader_blob,
        "git-lfs-authenticate '/demo.git' download",
    );
    assert_eq!(dl_rc, 0, "reader collaborator must be allowed LFS download");
    assert!(serde_json::from_slice::<serde_json::Value>(&dl_out).is_ok());

    let (_ul_out, ul_rc) = run_lfs_auth(
        &reader_sk,
        &reader_blob,
        "git-lfs-authenticate '/demo.git' upload",
    );
    assert_ne!(ul_rc, 0, "reader collaborator must be denied LFS upload");

    stop.store(true, Ordering::SeqCst);
    handle.join().expect("join").expect("server exit ok");
}

#[test]
fn strict_kex_fails_closed_on_unexpected_pre_newkeys_packet() {
    let repo_dir = TempDir::new().expect("repo dir");
    let _oid = seed_bare_repo(repo_dir.path(), b"strict kex test\n");

    let host_sk = SigningKey::from_bytes(&[0x71u8; 32]);
    let user_sk = SigningKey::from_bytes(&[0x72u8; 32]);
    let user_pub_blob = build_ed25519_pub_blob(&user_sk);
    let user_b64 = base64::engine::general_purpose::STANDARD.encode(&user_pub_blob);
    let ak = format!("ssh-ed25519 {user_b64} strict@example.invalid\n");

    let (_cfg, addr, host_blob, stop, handle) =
        spawn_test_ssh_server(repo_dir.path().to_path_buf(), &host_sk, &ak);

    let mut stream = TcpStream::connect(addr).expect("connect ssh");
    stream.set_nodelay(true).expect("nodelay");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("write timeout");

    let client_id = "SSH-2.0-arks-strict-kex-probe";
    let server_id = read_id_line(&mut stream);
    assert!(server_id.starts_with("SSH-2.0-arks"));
    stream
        .write_all(format!("{client_id}\r\n").as_bytes())
        .expect("write id");
    stream.flush().expect("flush id");

    let server_kexinit = read_cleartext_packet(&mut stream);
    assert_eq!(server_kexinit[0], 20);
    let client_kexinit = build_client_kexinit(true);
    write_cleartext_packet(&mut stream, &client_kexinit);

    let (state, c_init) = client_init_mlkem768x25519();
    let mut init_pkt = vec![30];
    init_pkt.extend(encode_ssh_string(&c_init));
    write_cleartext_packet(&mut stream, &init_pkt);

    let reply = read_cleartext_packet(&mut stream);
    assert_eq!(reply[0], 31);
    let mut off = 1usize;
    let r_host = read_ssh_bytes(&reply, &mut off);
    let s_reply = read_ssh_bytes(&reply, &mut off);
    let _host_sig = read_ssh_bytes(&reply, &mut off);
    assert_eq!(r_host, host_blob);

    let shared_k = client_finish_mlkem768x25519(state, &s_reply).expect("kex finish");
    let srv_newkeys = read_cleartext_packet(&mut stream);
    assert_eq!(srv_newkeys, vec![21]);

    // Inject unexpected SSH_MSG_IGNORE (2) before NEWKEYS under strict_kex -> server MUST abort!
    let mut ignore_pkt = vec![2];
    ignore_pkt.extend(encode_ssh_string(b"terrapin-probe"));
    write_cleartext_packet(&mut stream, &ignore_pkt);

    // Follow with NEWKEYS + encrypted SERVICE_REQUEST: server must have already closed the connection.
    let _ = stream.write_all(&[0, 0, 0, 12, 10, 21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let exchange_hash = compute_mlkem768x25519_exchange_hash(
        client_id.as_bytes(),
        server_id.as_bytes(),
        &client_kexinit,
        &server_kexinit,
        &r_host,
        &c_init,
        &s_reply,
        &shared_k,
    );
    let encoded_k = encode_hybrid_k_string(&shared_k);
    let c2s_iv = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &exchange_hash, b'A', 12);
    let s2c_iv = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &exchange_hash, b'B', 12);
    let c2s_key = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &exchange_hash, b'C', 32);
    let s2c_key = derive_ssh_key_sha256(&encoded_k, &exchange_hash, &exchange_hash, b'D', 32);
    let mut c2s = OpenSshAes256Gcm::new(&c2s_key, &c2s_iv).expect("c2s");
    let mut s2c = OpenSshAes256Gcm::new(&s2c_key, &s2c_iv).expect("s2c");

    let mut svc_req = vec![5];
    svc_req.extend(encode_ssh_string(b"ssh-userauth"));
    let _ = c2s.write_packet(&mut stream, &svc_req);
    assert!(
        s2c.open_packet(&mut stream).is_err(),
        "server must fail closed under strict_kex when receiving unexpected pre-NEWKEYS packet"
    );

    stop.store(true, Ordering::SeqCst);
    handle.join().expect("join").expect("server exit ok");
}
