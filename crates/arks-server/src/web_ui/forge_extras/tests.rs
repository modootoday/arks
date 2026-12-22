use super::webhooks::{
    SsrfGuardedResolver, check_resolved_dns_ssrf, deliver_webhook_ureq_with_policy,
    deliver_webhook_ureq_with_resolver,
};
use super::*;
use crate::web_ui::store::WebhookRecord;

#[test]
fn hmac_sha256_matches_rfc_4231_test_vector_2() {
    // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
    let mac = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        mac,
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
}

#[test]
fn webhook_ssrf_guard_blocks_metadata_private_and_non_http_schemes() {
    assert!(is_ssrf_blocked_url_strict(
        "http://169.254.169.254/latest/meta-data/",
        true
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://metadata.google.internal/computeMetadata/v1/",
        true
    ));
    assert!(is_ssrf_blocked_url_strict("http://10.0.0.5/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://172.16.0.1/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://192.168.1.10/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://0.1.2.3/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://[fc00::1]/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://[fe80::1]/hook", true));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::ffff:169.254.169.254]/latest",
        true
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::ffff:127.0.0.1]/hook",
        false
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::169.254.169.254]/latest",
        true
    ));
    assert!(is_ssrf_blocked_url_strict(
        "http://[::127.0.0.1]/hook",
        false
    ));
    assert!(!is_ssrf_blocked_url_strict("http://[::1]:8080/hook", true));
    assert!(is_ssrf_blocked_url_strict("http://[::1]:8080/hook", false));
    assert!(is_ssrf_blocked_url_strict("file:///etc/passwd", true));
    assert!(is_ssrf_blocked_url_strict(
        "http://127.0.0.1:8080/hook",
        false
    ));
    assert!(is_ssrf_blocked_url_strict("http://localhost/hook", false));
    assert!(!is_ssrf_blocked_url_strict(
        "https://hooks.example.com/arks",
        false
    ));
}

#[test]
fn webhook_ssrf_resolver_rejects_rebinding_and_special_ips_with_403() {
    use std::net::{SocketAddr, TcpListener};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Direct policy checks on 0.0.0.0/8 and IPv4-compatible IPv6 addresses.
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://0.1.2.3/hook",
            "ping",
            "sha256=abc",
            "{}",
            false,
            true
        ),
        403
    );
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://[::127.0.0.1]/hook",
            "ping",
            "sha256=abc",
            "{}",
            false,
            false
        ),
        403
    );
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://[::169.254.169.254]/latest",
            "ping",
            "sha256=abc",
            "{}",
            false,
            true
        ),
        403
    );

    // Connect-time resolver rejection prevents DNS-rebinding TOCTOU to loopback/metadata IPs.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let hit = Arc::new(AtomicBool::new(false));
    let hit_bg = Arc::clone(&hit);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            if listener.accept().is_ok() {
                hit_bg.store(true, Ordering::SeqCst);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });

    let rebind_loopback = SsrfGuardedResolver {
        allow_private: false,
        allow_loopback: false,
        lookup: move |_: &str| -> std::io::Result<Vec<SocketAddr>> { Ok(vec![addr]) },
    };
    let status_loopback = deliver_webhook_ureq_with_resolver(
        "http://rebind.example.invalid/hook",
        "push",
        "sha256=abc",
        "{}",
        rebind_loopback,
    );
    assert_eq!(status_loopback, 403);

    let rebind_zero_net = SsrfGuardedResolver {
        allow_private: false,
        allow_loopback: true,
        lookup: |_: &str| -> std::io::Result<Vec<SocketAddr>> {
            Ok(vec!["0.1.2.3:80".parse().unwrap()])
        },
    };
    assert_eq!(
        deliver_webhook_ureq_with_resolver(
            "http://rebind.example.invalid/hook",
            "push",
            "sha256=abc",
            "{}",
            rebind_zero_net,
        ),
        403
    );

    let rebind_v6_compat = SsrfGuardedResolver {
        allow_private: false,
        allow_loopback: true,
        lookup: |_: &str| -> std::io::Result<Vec<SocketAddr>> {
            Ok(vec!["[::169.254.169.254]:80".parse().unwrap()])
        },
    };
    assert_eq!(
        deliver_webhook_ureq_with_resolver(
            "http://rebind.example.invalid/hook",
            "push",
            "sha256=abc",
            "{}",
            rebind_v6_compat,
        ),
        403
    );

    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap();
    assert!(
        !hit.load(Ordering::SeqCst),
        "SSRF-guarded resolver must block connection before TCP connect"
    );
}

#[test]
fn webhook_ssrf_default_blocks_loopback_and_does_not_follow_redirects() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Default policy blocks loopback (127.0.0.1 / localhost) with 403 without connecting.
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://127.0.0.1:9/hook",
            "ping",
            "sha256=abc",
            "{}",
            false,
            false
        ),
        403
    );
    assert_eq!(
        deliver_webhook_ureq_with_policy(
            "http://localhost:9/hook",
            "ping",
            "sha256=abc",
            "{}",
            false,
            false
        ),
        403
    );
    // Pre-connect DNS resolution check blocks localhost even if string check were bypassed.
    assert_eq!(
        check_resolved_dns_ssrf("http://localhost:80/hook", false, false),
        Err(403)
    );

    // Redirect non-following (.redirects(0)): 302 redirect to a forbidden second server
    // must NOT be followed!
    let target_hit = Arc::new(AtomicBool::new(false));
    let target_hit_bg = Arc::clone(&target_hit);
    let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target_addr = target_listener.local_addr().unwrap();
    target_listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let t_handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            if let Ok((mut s, _)) = target_listener.accept() {
                target_hit_bg.store(true, Ordering::SeqCst);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });

    let redir_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let redir_addr = redir_listener.local_addr().unwrap();
    let r_handle = std::thread::spawn(move || {
        let (mut s, _) = redir_listener.accept().unwrap();
        let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let mut req = Vec::new();
        let mut buf = [0u8; 2048];
        let mut header_end = None;
        let mut content_len = 0usize;
        loop {
            match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    req.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdrs = String::from_utf8_lossy(&req[..pos]);
                        for line in hdrs.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && req.len() >= end + content_len
                    {
                        break;
                    }
                }
            }
        }
        let resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let _ = s.write_all(resp.as_bytes());
        let _ = s.flush();
        let _ = s.shutdown(std::net::Shutdown::Write);
    });

    let status = deliver_webhook_ureq_with_policy(
        &format!("http://{redir_addr}/hook"),
        "ping",
        "sha256=abc",
        "{}",
        false,
        true,
    );
    r_handle.join().unwrap();
    stop.store(true, Ordering::SeqCst);
    t_handle.join().unwrap();

    assert_eq!(status, 302, "redirects(0) must return 302 directly");
    assert!(
        !target_hit.load(Ordering::SeqCst),
        "webhook client MUST NOT follow HTTP redirects to another host"
    );
}

#[test]
fn handle_test_webhook_blocks_ssrf_and_records_403() {
    let tmp = tempfile::TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("objects")).unwrap();
    fs::create_dir_all(tmp.path().join("refs/heads")).unwrap();
    fs::write(tmp.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let repo = Repository::open(tmp.path()).unwrap();
    let ctx = RepoContext::from_repo(&repo, None);

    ForgeStore::update(repo.common_dir(), |s| {
        s.next_webhook_id = 2;
        s.webhooks.push(WebhookRecord {
            id: 1,
            url: "http://169.254.169.254/latest/meta-data/".into(),
            secret: "sec".into(),
            events: vec!["push".into()],
            active: true,
            created_at: 1,
        });
    })
    .unwrap();

    let resp = handle_test_webhook(&repo, &ctx, "1");
    assert_eq!(resp.status, 303);
    let st = ForgeStore::load_shared(repo.common_dir());
    assert_eq!(st.webhook_deliveries.len(), 1);
    assert_eq!(st.webhook_deliveries[0].status, 403);
}
