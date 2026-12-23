//! Keep-Alive soak of `arks serve`.
//!
//! The test counts the open files of its whole process, so it is the only one
//! in this binary.

use arks_server::{ServeHttpOptions, spawn_loopback_with_opts, web_ui_page_handler};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;

fn ok(dir: &Path, args: &[&str]) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "WebUI Test")
        .env("GIT_AUTHOR_EMAIL", "webui@example.com")
        .env("GIT_COMMITTER_NAME", "WebUI Test")
        .env("GIT_COMMITTER_EMAIL", "webui@example.com")
        .args(args)
        .output()
        .expect("spawn arks");
    assert!(out.status.success(), "arks {args:?} failed: {out:?}");
}

/// Read one framed HTTP/1.1 response from a persistent stream using Content-Length.
fn read_keepalive_response(stream: &mut TcpStream) -> (u16, String, String) {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).unwrap();
        assert!(n > 0, "unexpected EOF while reading keep-alive headers");
        buf.extend_from_slice(&tmp[..n]);
    };
    let hdr_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let status: u16 = hdr_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let content_len: usize = hdr_str
        .lines()
        .find_map(|l| {
            let lower = l.to_ascii_lowercase();
            lower
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    let total = body_start + content_len;
    while buf.len() < total {
        let n = stream.read(&mut tmp).unwrap();
        assert!(n > 0, "unexpected EOF while reading keep-alive body");
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[body_start..total]).to_string();
    (status, hdr_str, body)
}

#[test]
fn serve_v160_keepalive_reuse_and_256_soak_fd_stable() {
    let dir = tempfile::tempdir().unwrap();
    ok(dir.path(), &["init", "-b", "main"]);
    fs::write(dir.path().join("README.md"), "# keepalive\n").unwrap();
    ok(dir.path(), &["add", "README.md"]);
    ok(dir.path(), &["commit", "-m", "init"]);

    let git_dir = dir.path().join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(git_dir.clone())),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Single persistent TCP socket executing 16 sequential HTTP/1.1 Keep-Alive requests.
    {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        for i in 0..16 {
            let req = if i == 15 {
                "GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            } else {
                "GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n"
            };
            s.write_all(req.as_bytes()).unwrap();
            let (st, hdr, body) = read_keepalive_response(&mut s);
            assert_eq!(st, 200);
            assert!(body.contains("\"status\":\"ok\""));
            if i < 15 {
                assert!(
                    hdr.to_ascii_lowercase().contains("connection: keep-alive"),
                    "expected keep-alive header on request {i}, got: {hdr}"
                );
            } else {
                assert!(
                    hdr.to_ascii_lowercase().contains("connection: close"),
                    "expected close header on final request, got: {hdr}"
                );
            }
        }
    }

    // 2. 256-request Keep-Alive soak across 8 persistent connections (32 reqs each), checking fd stability on Linux.
    #[cfg(target_os = "linux")]
    let fd_before = fs::read_dir("/proc/self/fd")
        .map(|d| d.count())
        .unwrap_or(0);

    let mut workers = Vec::new();
    for _ in 0..8 {
        workers.push(std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            for j in 0..32 {
                let conn = if j == 31 { "close" } else { "keep-alive" };
                let req = format!(
                    "GET /api/v1/issues HTTP/1.1\r\nHost: localhost\r\nConnection: {conn}\r\n\r\n"
                );
                s.write_all(req.as_bytes()).unwrap();
                let (st, _, body) = read_keepalive_response(&mut s);
                assert_eq!(st, 200);
                assert_eq!(body.trim(), "[]");
            }
        }));
    }
    for w in workers {
        w.join().unwrap();
    }

    // Allow worker threads to unwind socket handles before measuring fd count.
    std::thread::sleep(std::time::Duration::from_millis(50));
    #[cfg(target_os = "linux")]
    {
        let fd_after = fs::read_dir("/proc/self/fd")
            .map(|d| d.count())
            .unwrap_or(0);
        let fd_delta = fd_after.saturating_sub(fd_before);
        let max_delta = if std::env::var("ARKS_STRICT_FD_DELTA_ZERO").as_deref() == Ok("1") {
            0
        } else {
            // A real leak across 256 requests would add far more than 16.
            16
        };
        assert!(
            fd_delta <= max_delta,
            "256-request Keep-Alive soak leaked file descriptors (before={fd_before}, after={fd_after}, max_delta={max_delta})"
        );
    }

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}
