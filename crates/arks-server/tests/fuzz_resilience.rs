//! V3 High-Intensity Parser Fuzz-Resilience & Malformed-Input Panic-Freedom Suite.
//!
//! Exercises Git object/patch/zlib/pkt-line/capability parsers, live HTTP/Smart-HTTP/LFS/Web-UI
//! sockets, and live SSH wire sockets with deterministic malformed & pseudo-random corpora to
//! prove panic-freedom and service liveness under adversarial input.

use arks_object::{Commit, Tree, parse_mailbox, parse_patch, parse_unified_diff, zlib_decompress};
use arks_oid::OidKind;
use arks_protocol::{
    decode_packet, decode_packets, parse_capabilities, parse_v1_advertisement_payload,
    parse_v2_capability_advertisement,
};
use arks_server::{
    ServeHttpOptions, ServeSshOptions, spawn_loopback_ssh, spawn_loopback_with_opts,
    web_ui_page_handler_with_actions,
};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn gen_fuzz_bytes(seed: &mut u64, len: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(len);
    for _ in 0..len {
        buf.push((xorshift64(seed) & 0xff) as u8);
    }
    buf
}

fn init_minimal_bare_git_dir(git_dir: &Path) {
    std::fs::create_dir_all(git_dir.join("objects/info")).unwrap();
    std::fs::create_dir_all(git_dir.join("objects/pack")).unwrap();
    std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    std::fs::create_dir_all(git_dir.join("refs/tags")).unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        git_dir.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = true\n",
    )
    .unwrap();
}

#[test]
fn fuzz_git_object_patch_and_zlib_parsers_never_panic() {
    let mut seed = 0x5eed_cafe_1234_5678u64;
    let edge_cases: &[&[u8]] = &[
        b"",
        b"\0",
        b"\0\0\0\0\0\0\0\0",
        b"tree \0\nparent \nauthor \ncommitter \n\n",
        b"tree 0000000000000000000000000000000000000000\n",
        b"100644 file\0short",
        b"40000 dir\0\xff\xfe\xfd\xfc\xfb\xfa\xf9\xf8\xf7\xf6\xf5\xf4\xf3\xf2\xf1\xf0\xef\xee\xed\xec",
        b"diff --git a/x b/x\n@@ -99999999,99999999 +1,1 @@\n-a\n+b\n",
        b"From 0000000000000000000000000000000000000000 Mon Sep 17 00:00:00 2001\nSubject: [PATCH]\n---\n",
        b"\x78\x9c\xff\xff\xff\xff",
        b"\xff\xfe\xfd\x00\x0a\x0d",
    ];
    for &case in edge_cases {
        let _ = Commit::decode(case);
        let _ = Tree::decode(case, OidKind::Sha1);
        let _ = zlib_decompress(case);
        let s = String::from_utf8_lossy(case);
        let _ = parse_patch(&s);
        let _ = parse_mailbox(&s);
        let _ = parse_unified_diff(case);
    }
    for i in 0..512 {
        let len = (i * 17) % 512;
        let payload = gen_fuzz_bytes(&mut seed, len);
        let _ = Commit::decode(&payload);
        let _ = Tree::decode(&payload, OidKind::Sha1);
        let _ = zlib_decompress(&payload);
        let s = String::from_utf8_lossy(&payload);
        let _ = parse_patch(&s);
        let _ = parse_mailbox(&s);
        let _ = parse_unified_diff(&payload);
    }
}

#[test]
fn fuzz_git_protocol_pktline_and_capabilities_never_panic() {
    let mut seed = 0xdead_beef_9876_5432u64;
    let edge_cases: &[&[u8]] = &[
        b"",
        b"0",
        b"00",
        b"000",
        b"0000",
        b"0001",
        b"0002",
        b"0003",
        b"0004",
        b"zzzz",
        b"ffff",
        b"fffftruncated",
        b"-001",
        b"\0\0\0\0",
        b"0010short",
        b"version 2\nagent=fuzz\n\0\0",
    ];
    for &case in edge_cases {
        let _ = decode_packet(case);
        let _ = decode_packets(case);
        let _ = parse_v1_advertisement_payload(case);
        let _ = parse_v2_capability_advertisement(case);
        let s = String::from_utf8_lossy(case);
        let _ = parse_capabilities(&s);
    }
    for i in 0..512 {
        let len = (i * 13) % 256;
        let payload = gen_fuzz_bytes(&mut seed, len);
        let _ = decode_packet(&payload);
        let _ = decode_packets(&payload);
        let _ = parse_v1_advertisement_payload(&payload);
        let _ = parse_v2_capability_advertisement(&payload);
        let s = String::from_utf8_lossy(&payload);
        let _ = parse_capabilities(&s);
    }
}

fn send_raw_tcp(addr: std::net::SocketAddr, payload: &[u8]) {
    if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
        let _ = stream.write_all(payload);
        let _ = stream.flush();
        let mut drain = [0u8; 512];
        let _ = stream.read(&mut drain);
    }
}

#[test]
fn fuzz_live_http_smart_git_lfs_archive_and_stay_healthy() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join("fuzz.git");
    init_minimal_bare_git_dir(&git_dir);

    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler_with_actions(git_dir.clone(), true)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    let malformed_http: &[&[u8]] = &[
        b"",
        b"\r\n\r\n",
        b"GARBAGE_NO_VERSION\r\n\r\n",
        b"GET /\0/etc/passwd HTTP/1.1\r\nHost: localhost\r\n\r\n",
        b"GET /blob/main/../../../../etc/passwd HTTP/1.1\r\nHost: localhost\r\n\r\n",
        b"GET /archive/../../etc.tar.gz HTTP/1.1\r\nHost: localhost\r\n\r\n",
        b"GET /archive/nonexistent.zip HTTP/1.1\r\nHost: localhost\r\n\r\n",
        b"GET /commit/not-a-sha.patch HTTP/1.1\r\nHost: localhost\r\n\r\n",
        b"POST /git-upload-pack HTTP/1.1\r\nHost: localhost\r\nContent-Length: 999999999999\r\n\r\n",
        b"POST /git-upload-pack HTTP/1.1\r\nHost: localhost\r\nContent-Length: -5\r\n\r\n",
        b"POST /git-upload-pack HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\n\r\nzzzz000000",
        b"POST /git-receive-pack HTTP/1.1\r\nHost: localhost\r\nContent-Length: 12\r\n\r\nPACK\x00\x00\x00\x99\xff\xff\xff\xff",
        b"POST /info/lfs/objects/batch HTTP/1.1\r\nHost: localhost\r\nContent-Length: 9\r\n\r\n{bad json",
        b"POST /api/v1/issues HTTP/1.1\r\nHost: localhost\r\nContent-Length: 7\r\n\r\n[broken",
        b"GET /%ff%fe%fd HTTP/1.1\r\nHost: localhost\r\n\r\n",
        b"OPTIONS * HTTP/1.1\r\nHost: localhost\r\n\r\n",
    ];
    for &req in malformed_http {
        send_raw_tcp(addr, req);
    }

    let mut seed = 0x1122_3344_5566_7788u64;
    for i in 0..64 {
        let payload = gen_fuzz_bytes(&mut seed, 16 + (i * 11) % 128);
        send_raw_tcp(addr, &payload);
    }

    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    assert!(
        resp.starts_with("HTTP/1.1 200") || resp.starts_with("HTTP/1.0 200"),
        "server must stay healthy after malformed HTTP/Git/LFS fuzz corpus, got: {resp}"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn fuzz_live_ssh_wire_frames_and_stay_alive() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join("ssh-fuzz.git");
    init_minimal_bare_git_dir(&git_dir);

    let (addr, stop, handle) = spawn_loopback_ssh(ServeSshOptions::with_defaults(
        "127.0.0.1:0".parse().unwrap(),
        git_dir.clone(),
    ))
    .unwrap();

    let malformed_ssh: &[&[u8]] = &[
        b"",
        b"NOT-SSH\r\n",
        b"SSH-1.99-legacy\r\n",
        b"SSH-2.0-fuzz\r\n\xff\xff\xff\xff\x00\x00",
        b"SSH-2.0-fuzz\r\n\x00\x00\x00\x00\x00",
        b"SSH-2.0-fuzz\r\n\x00\x00\x00\x08\x02\x14\x00\x00\x00\x00\x00\x00",
        b"\0\0\0\0\0\0\0\0\0\0\0\0",
    ];
    for &frame in malformed_ssh {
        send_raw_tcp(addr, frame);
    }

    let mut seed = 0xaabb_ccdd_eeff_0011u64;
    for i in 0..32 {
        let mut payload = b"SSH-2.0-fuzz\r\n".to_vec();
        payload.extend_from_slice(&gen_fuzz_bytes(&mut seed, 8 + (i * 7) % 64));
        send_raw_tcp(addr, &payload);
    }

    // Verify SSH listener still responds with a valid SSH-2.0 banner
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut banner = [0u8; 64];
    let n = stream.read(&mut banner).unwrap();
    let banner_str = String::from_utf8_lossy(&banner[..n]);
    assert!(
        banner_str.starts_with("SSH-2.0-"),
        "SSH server must stay alive and emit SSH-2.0 banner after wire fuzzing, got: {banner_str:?}"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}
