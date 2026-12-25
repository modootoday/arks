use super::auth::{
    SshAuthIdentity, check_ssh_repo_rbac, is_publickey_or_cert_authorized, resolve_ssh_identity,
    verify_publickey_against_authorized,
};
use super::channel::{
    SshChannelPipe, dispatch_git_exec_to_pack, open_ssh_repo, parse_git_exec_service,
    run_session_channel_pack, sanitize_lfs_repo_arg,
};
use super::transport::{
    PeerKexInit, SshTransport, encrypted_transport_selfcheck, is_wrong_kex_guess,
    read_encrypted_packet, write_encrypted_packet, x25519_shared_as_mpint,
};
use super::*;
use crate::push_policy::Pusher;
use crate::ssh_openssh_chacha::OpenSshChaCha;
use crate::web_ui::store::ForgeStore;
use ed25519_dalek::SigningKey;
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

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

    let alice_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &alice_blob);
    let bob_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bob_blob);
    let carol_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &carol_blob);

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
    let admin_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &admin_blob);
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

/// The client ends its data, and closes the channel only a while later: the server has to stay
/// until the client has disconnected, or ssh ends with an error after a command that succeeded.
#[test]
fn a_session_lasts_until_the_client_has_closed_it() {
    let keys = ([0x31u8; 64], [0x32u8; 64]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let said_all = Arc::new(AtomicBool::new(false));
    let said = Arc::clone(&said_all);
    let client = thread::spawn(move || {
        let mut sock = TcpStream::connect(addr).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut c2s = OpenSshChaCha::new(&keys.0, 0).unwrap();
        let mut s2c = OpenSshChaCha::new(&keys.1, 0).unwrap();
        let mut open = vec![90];
        open.extend(ssh_string(b"session"));
        for number in [7, SSH_LOCAL_INITIAL_WINDOW, SSH_LOCAL_MAX_PACKET] {
            open.extend_from_slice(&number.to_be_bytes());
        }
        write_encrypted_packet(&mut sock, &mut c2s, &open).unwrap();
        let mut exec = vec![98, 0, 0, 0, 0];
        exec.extend(ssh_string(b"exec"));
        exec.push(1);
        exec.extend(ssh_string(b"true"));
        write_encrypted_packet(&mut sock, &mut c2s, &exec).unwrap();
        // Channel open, exec accepted, exit status, end of data, close.
        let got: Vec<u8> = (0..5)
            .map(|_| read_encrypted_packet(&mut sock, &mut s2c, 65_536).unwrap()[0])
            .collect();
        assert_eq!(got, [91, 99, 98, 96, 97]);
        write_encrypted_packet(&mut sock, &mut c2s, &[96, 0, 0, 0, 0]).unwrap();
        thread::sleep(Duration::from_millis(300));
        said.store(true, Ordering::SeqCst);
        write_encrypted_packet(&mut sock, &mut c2s, &[97, 0, 0, 0, 0]).unwrap();
        let mut disconnect = vec![1, 0, 0, 0, 11];
        disconnect.extend(ssh_string(b"disconnected by user"));
        disconnect.extend(ssh_string(b""));
        write_encrypted_packet(&mut sock, &mut c2s, &disconnect).unwrap();
    });
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let user = SshAuthIdentity {
        request_user: "git".into(),
        key_comment_user: None,
        public_blob: Vec::new(),
    };
    let mut notes = Vec::new();
    let c2s = OpenSshChaCha::new(&keys.0, 0).unwrap();
    let s2c = OpenSshChaCha::new(&keys.1, 0).unwrap();
    let mut transport = SshTransport::for_test(&mut stream, c2s, s2c);
    run_session_channel_pack(&mut transport, dir.path(), &user, &mut notes).unwrap();
    let ended_in_order = said_all.load(Ordering::SeqCst);
    drop(stream);
    client.join().unwrap();
    assert!(
        ended_in_order,
        "the server left before the client had closed"
    );
}
