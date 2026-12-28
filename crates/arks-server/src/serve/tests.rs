use super::connection::read_http_body_with_deadline;
use super::dispatch::{
    maybe_gzip_response, write_http_response_full, write_http_response_with_options,
};
use super::*;
use crate::auth::basic_authorization_header;
use arks_repo::Repository;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use tempfile::TempDir;

fn raw_http_exchange(addr: SocketAddr, request: &str) -> String {
    let mut sock = TcpStream::connect(addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    sock.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = sock.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

fn seed_empty_bare(dir: &Path) {
    std::fs::create_dir_all(dir.join("objects")).unwrap();
    std::fs::create_dir_all(dir.join("refs/heads")).unwrap();
    std::fs::write(dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
}

#[test]
fn basic_auth_gates_pages_on_single_and_multi_repo_while_exempting_health_and_metrics() {
    let dir = TempDir::new().unwrap();
    seed_empty_bare(dir.path());
    let auth_hdr = basic_authorization_header("alice", "s3cret");

    for multi_repo_root in [false, true] {
        let page_hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&page_hits);
        let pages: PageHandler = Arc::new(move |req: &HttpRequest| {
            hits_cb.fetch_add(1, Ordering::SeqCst);
            Some(HttpResponse {
                status: 200,
                content_type: "text/plain; charset=utf-8".into(),
                body: format!("page:{}\n", req.path).into_bytes(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            })
        });
        let opts = ServeHttpOptions {
            basic_auth: Some(BasicAuthConfig::single("alice", "s3cret")),
            pages: Some(pages),
            multi_repo_root,
            ..ServeHttpOptions::default()
        };
        let (addr, stop, handle) =
            spawn_loopback_with_opts(dir.path().to_path_buf(), opts).unwrap();

        // Unauthenticated Web UI and Kinetic API routes MUST return 401 before invoking pages.
        for path in ["/", "/api/v1/kinetic/status"] {
            let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
            let resp = raw_http_exchange(addr, &req);
            assert!(
                resp.starts_with("HTTP/1.1 401 Unauthorized"),
                "multi_repo={multi_repo_root} path={path} must require Basic Auth: {resp}"
            );
            assert!(resp.contains("WWW-Authenticate: Basic realm=\"arks\""));
        }
        assert_eq!(
            page_hits.load(Ordering::SeqCst),
            0,
            "pages handler must never run before Basic Auth succeeds (multi_repo={multi_repo_root})"
        );

        // Health and metrics endpoints remain exempt.
        for exempt in ["/healthz", "/readyz", "/metrics"] {
            let req = format!("GET {exempt} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
            let resp = raw_http_exchange(addr, &req);
            assert!(
                resp.starts_with("HTTP/1.1 200 OK"),
                "exempt endpoint {exempt} must succeed without auth: {resp}"
            );
        }

        // Authenticated request reaches pages cleanly.
        let authed_req = format!(
            "GET / HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {auth_hdr}\r\nConnection: close\r\n\r\n"
        );
        let authed_resp = raw_http_exchange(addr, &authed_req);
        assert!(
            authed_resp.starts_with("HTTP/1.1 200 OK") && authed_resp.contains("page:/"),
            "authenticated request must reach pages: {authed_resp}"
        );
        assert_eq!(page_hits.load(Ordering::SeqCst), 1);

        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap().unwrap();
    }
}

#[test]
fn cross_origin_write_rejected_when_pages_enabled() {
    let dir = TempDir::new().unwrap();
    seed_empty_bare(dir.path());
    let pages: PageHandler = Arc::new(|_req: &HttpRequest| None);
    let opts = ServeHttpOptions {
        pages: Some(pages.clone()),
        ..ServeHttpOptions::default()
    };

    // Unit-level checks across all mutating Git / LFS / WebDAV verbs.
    for (method, path) in [
        ("POST", "/git-receive-pack"),
        ("POST", "/demo.git/git-receive-pack"),
        ("PUT", "/info/lfs/objects/deadbeef"),
        ("PUT", "/refs/heads/main"),
        ("MOVE", "/objects/ab/cdef"),
        ("DELETE", "/refs/heads/topic"),
        ("LOCK", "/refs/heads/main"),
        ("UNLOCK", "/refs/heads/main"),
    ] {
        let mut cross = HttpRequest::new(method, path, "", Vec::new());
        cross.host = Some("127.0.0.1:8080".into());
        cross.origin = Some("https://evil.example".into());
        let resp = check_cross_origin_write(&opts, &cross)
            .expect("cross-origin mutating write must be rejected");
        assert_eq!(resp.status, 403, "{method} {path} must return 403");
        assert!(
            String::from_utf8_lossy(&resp.body).contains("cross-origin write rejected"),
            "{}",
            String::from_utf8_lossy(&resp.body)
        );

        let mut same = cross.clone();
        same.origin = Some("http://127.0.0.1:8080".into());
        assert!(
            check_cross_origin_write(&opts, &same).is_none(),
            "same-origin {method} {path} must be allowed"
        );

        let mut no_origin = cross.clone();
        no_origin.origin = None;
        assert!(
            check_cross_origin_write(&opts, &no_origin).is_none(),
            "missing Origin without Sec-Fetch-Site on {method} {path} must be allowed"
        );

        let mut cross_fetch_site = no_origin.clone();
        cross_fetch_site.sec_fetch_site = Some("cross-site".into());
        let resp = check_cross_origin_write(&opts, &cross_fetch_site)
            .expect("Sec-Fetch-Site: cross-site without Origin must be rejected");
        assert_eq!(resp.status, 403, "{method} {path} must return 403");

        let mut same_fetch_site = no_origin;
        same_fetch_site.sec_fetch_site = Some("same-origin".into());
        assert!(
            check_cross_origin_write(&opts, &same_fetch_site).is_none(),
            "Sec-Fetch-Site: same-origin without Origin on {method} {path} must be allowed"
        );
    }

    // Live loopback enforcement when pages is enabled.
    let (addr, stop, handle) = spawn_loopback_with_opts(dir.path().to_path_buf(), opts).unwrap();
    let req = format!(
        "POST /git-receive-pack HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example\r\nContent-Length: 4\r\nConnection: close\r\n\r\n0000"
    );
    let resp = raw_http_exchange(addr, &req);
    assert!(
        resp.starts_with("HTTP/1.1 403 Forbidden") && resp.contains("cross-origin write rejected"),
        "live loopback must reject cross-origin receive-pack with 403: {resp}"
    );
    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();
}

#[test]
fn webdav_writes_require_forge_auth_and_lfs_honors_forwarded_proto_https() {
    let dir = TempDir::new().unwrap();
    seed_empty_bare(dir.path());

    let reader_pat = "arks_pat_reader_test_token";
    let reader_hash = {
        let digest = Sha256::digest(reader_pat.as_bytes());
        let mut s = String::with_capacity(64);
        for b in digest {
            s.push_str(&format!("{b:02x}"));
        }
        s
    };

    let mut store = crate::web_ui::store::ForgeStore::load(dir.path());
    store.users.push(crate::web_ui::store::UserAccount {
        username: "reader1".into(),
        password_hash: "x".into(),
        role: "reader".into(),
        ssh_keys: Vec::new(),
        created_at: 1,
        totp_secret_b32: None,
        recovery_codes: Vec::new(),
        external_ids: Vec::new(),
    });
    store.pats.push(crate::web_ui::store::PatRecord {
        id: 1,
        username: "reader1".into(),
        name: "read".into(),
        token_hash: reader_hash,
        prefix: "arks_pat_r".into(),
        created_at: 1,
        scopes: Vec::new(),
        expires_at: None,
        last_used_at: None,
    });
    store.save(dir.path()).unwrap();

    let (addr, stop, handle) =
        spawn_loopback_with_opts(dir.path().to_path_buf(), ServeHttpOptions::default()).unwrap();

    // Unauthenticated mutating WebDAV verbs must receive 401 when ForgeStore has users.
    for (method, path) in [
        ("PUT", "/refs/heads/main"),
        ("MKCOL", "/objects/ab"),
        ("LOCK", "/refs/heads/main"),
        ("DELETE", "/refs/heads/main"),
    ] {
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let resp = raw_http_exchange(addr, &req);
        assert!(
            resp.starts_with("HTTP/1.1 401 Unauthorized"),
            "unauthenticated WebDAV {method} {path} must return 401: {resp}"
        );
    }

    // Reader PAT must receive 403 Forbidden on mutating WebDAV writes.
    let reader_put = format!(
        "PUT /refs/heads/main HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {reader_pat}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let reader_resp = raw_http_exchange(addr, &reader_put);
    assert!(
        reader_resp.starts_with("HTTP/1.1 403 Forbidden"),
        "reader role must be denied WebDAV PUT with 403: {reader_resp}"
    );

    // PROPFIND remains read-only discovery on public repos (207 Multi-Status).
    let propfind = format!(
        "PROPFIND / HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let prop_resp = raw_http_exchange(addr, &propfind);
    assert!(
        prop_resp.starts_with("HTTP/1.1 207 Multi-Status"),
        "PROPFIND discovery on public repo must return 207: {prop_resp}"
    );

    // Reverse-proxy `X-Forwarded-Proto: https` must produce `https://` LFS batch hrefs.
    let batch_body = format!(
        r#"{{"operation":"upload","objects":[{{"oid":"{}","size":4}}]}}"#,
        "a".repeat(64)
    );
    let lfs_req = format!(
        "POST /info/lfs/objects/batch HTTP/1.1\r\nHost: proxy.example.invalid\r\nX-Forwarded-Proto: https\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        batch_body.len(),
        batch_body
    );
    let lfs_resp = raw_http_exchange(addr, &lfs_req);
    assert!(
        lfs_resp.starts_with("HTTP/1.1 200 OK")
            && lfs_resp.contains("https://proxy.example.invalid/info/lfs/objects/"),
        "LFS batch must honor X-Forwarded-Proto: https: {lfs_resp}"
    );

    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();
}

#[test]
fn slow_post_body_dribble_hits_cumulative_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let client = thread::spawn(move || {
        let mut sock = TcpStream::connect(addr).unwrap();
        for _ in 0..8 {
            if sock.write_all(b"x").is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(60));
        }
    });

    let (mut srv, _) = listener.accept().unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 64];
    let completed = read_http_body_with_deadline(
        &mut srv,
        &mut buf,
        &mut tmp,
        1024,
        Duration::from_millis(200),
    )
    .unwrap();
    assert!(
        !completed,
        "Slow-POST dribble must time out against cumulative body deadline"
    );
    drop(srv);
    client.join().unwrap();
}

#[test]
fn html_security_headers_applied_to_html_and_excluded_from_git_wire() {
    let html_resp = HttpResponse {
        status: 200,
        content_type: "text/html; charset=utf-8".into(),
        body: b"<h1>ok</h1>".to_vec(),
        www_authenticate: None,
        extra_headers: Vec::new(),
    };
    let mut wire_http = Vec::new();
    write_http_response_with_options(&mut wire_http, &html_resp, false, None).unwrap();
    let http_str = String::from_utf8(wire_http).unwrap();
    assert!(http_str.contains("Content-Security-Policy: default-src 'self'"));
    assert!(http_str.contains("frame-ancestors 'none'"));
    assert!(http_str.contains("Permissions-Policy: camera=()"));
    assert!(http_str.contains("Cross-Origin-Opener-Policy: same-origin"));
    assert!(http_str.contains("Cross-Origin-Resource-Policy: same-origin"));
    assert!(http_str.contains("X-Content-Type-Options: nosniff"));
    assert!(http_str.contains("X-Frame-Options: DENY"));
    assert!(http_str.contains("Referrer-Policy: strict-origin-when-cross-origin"));
    assert!(!http_str.contains("upgrade-insecure-requests"));

    let mut wire_https = Vec::new();
    write_http_response_with_options(&mut wire_https, &html_resp, true, None).unwrap();
    let https_str = String::from_utf8(wire_https).unwrap();
    assert!(https_str.contains("upgrade-insecure-requests"));
    assert!(https_str.contains("Strict-Transport-Security:"));

    let git_resp = HttpResponse {
        status: 200,
        content_type: "application/x-git-upload-pack-advertisement".into(),
        body: b"001e# service=git-upload-pack\n0000".to_vec(),
        www_authenticate: None,
        extra_headers: Vec::new(),
    };
    let mut wire_git = Vec::new();
    write_http_response_with_options(&mut wire_git, &git_resp, false, None).unwrap();
    let git_str = String::from_utf8(wire_git).unwrap();
    assert!(!git_str.contains("Content-Security-Policy:"));
    assert!(!git_str.contains("Permissions-Policy:"));
    assert!(!git_str.contains("Cross-Origin-Opener-Policy:"));
    assert!(!git_str.contains("X-Frame-Options:"));
}

#[test]
fn head_and_options_semantics_follow_rfc9110() {
    let resp = HttpResponse {
        status: 200,
        content_type: "text/html; charset=utf-8".into(),
        body: b"<h1>hello</h1>".to_vec(),
        www_authenticate: None,
        extra_headers: Vec::new(),
    };
    let mut head_wire = Vec::new();
    write_http_response_full(&mut head_wire, &resp, false, None, true).unwrap();
    let head_str = String::from_utf8(head_wire).unwrap();
    assert!(head_str.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(head_str.contains("Content-Length: 14\r\n"));
    assert!(
        head_str.ends_with("\r\n\r\n"),
        "HEAD wire response must carry empty body: {head_str}"
    );

    let dir = TempDir::new().unwrap();
    seed_empty_bare(dir.path());
    let repo_dir = dir.path().to_path_buf();
    let pages: PageHandler =
        Arc::new(move |req: &HttpRequest| crate::web_ui::handle_web_ui(&repo_dir, req));
    let opts = ServeHttpOptions {
        pages: Some(pages),
        ..ServeHttpOptions::default()
    };
    let (addr, stop, handle) = spawn_loopback_with_opts(dir.path().to_path_buf(), opts).unwrap();

    let head_health = raw_http_exchange(
        addr,
        "HEAD /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(head_health.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(head_health.ends_with("\r\n\r\n"));

    let opt_health = raw_http_exchange(
        addr,
        "OPTIONS /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(opt_health.starts_with("HTTP/1.1 204 No Content\r\n"));
    assert!(opt_health.contains("Allow: GET, HEAD, OPTIONS\r\n"));

    let head_root = raw_http_exchange(
        addr,
        "HEAD / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(head_root.starts_with("HTTP/1.1 200 OK\r\n"), "{head_root}");
    assert!(head_root.ends_with("\r\n\r\n"));

    let opt_root = raw_http_exchange(
        addr,
        "OPTIONS / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(
        opt_root.starts_with("HTTP/1.1 204 No Content\r\n"),
        "{opt_root}"
    );
    assert!(
        opt_root.contains("Allow: GET, HEAD, OPTIONS\r\n"),
        "{opt_root}"
    );

    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();
}

#[test]
fn livez_readyz_and_gated_metrics_follow_o2() {
    let dir = TempDir::new().unwrap();
    seed_empty_bare(dir.path());
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let opts = ServeHttpOptions {
        shutdown_flag: Some(shutdown_flag.clone()),
        metrics_token: Some("secret-metrics-tok".into()),
        metrics_require_token: true,
        ..ServeHttpOptions::default()
    };
    let (addr, stop, handle) = spawn_loopback_with_opts(dir.path().to_path_buf(), opts).unwrap();

    let live = raw_http_exchange(
        addr,
        "GET /livez HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(live.starts_with("HTTP/1.1 200 OK\r\n"), "{live}");
    assert!(live.contains("\"alive\""));

    let ready_ok = raw_http_exchange(
        addr,
        "GET /readyz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(ready_ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ready_ok}");

    // Metrics without token -> 404 when gated.
    let met_denied = raw_http_exchange(
        addr,
        "GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(
        met_denied.starts_with("HTTP/1.1 404 Not Found\r\n"),
        "{met_denied}"
    );

    // Metrics with valid Bearer token -> 200 with full Prometheus series.
    let met_ok = raw_http_exchange(
        addr,
        "GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer secret-metrics-tok\r\nConnection: close\r\n\r\n",
    );
    assert!(met_ok.starts_with("HTTP/1.1 200 OK\r\n"), "{met_ok}");
    assert!(met_ok.contains("arks_git_upload_pack_total"));
    assert!(met_ok.contains("arks_git_receive_pack_total"));
    assert!(met_ok.contains("arks_lfs_bytes_total"));
    assert!(met_ok.contains("arks_build_info{version="));

    // Flipping shutdown_flag makes /readyz return 503 while /livez stays 200.
    shutdown_flag.store(true, Ordering::SeqCst);
    let ready_down = raw_http_exchange(
        addr,
        "GET /readyz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(
        ready_down.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "{ready_down}"
    );
    assert!(ready_down.contains("shutting_down"));

    let live_still = raw_http_exchange(
        addr,
        "GET /livez HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert!(live_still.starts_with("HTTP/1.1 200 OK\r\n"));

    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();
}

#[test]
fn gzip_compression_applies_to_html_and_excludes_git_wire() {
    let html_body = "<div>".to_string() + &"hello arks ".repeat(300) + "</div>";
    let mut html_resp = HttpResponse {
        status: 200,
        content_type: "text/html; charset=utf-8".into(),
        body: html_body.as_bytes().to_vec(),
        www_authenticate: None,
        extra_headers: vec![("Vary".into(), "HX-Request, Cookie".into())],
    };
    let req = HttpRequest::new("GET", "/issues", "", Vec::new())
        .with_header("Accept-Encoding", "gzip, deflate");
    maybe_gzip_response(&mut html_resp, &req);
    assert!(
        html_resp
            .extra_headers
            .contains(&("Content-Encoding".into(), "gzip".into()))
    );
    assert!(html_resp.body.len() < html_body.len());
    let mut dec = flate2::read::GzDecoder::new(html_resp.body.as_slice());
    let mut roundtrip = String::new();
    dec.read_to_string(&mut roundtrip).unwrap();
    assert_eq!(roundtrip, html_body);

    // Git wire path must NEVER be gzipped.
    let mut git_resp = HttpResponse {
        status: 200,
        content_type: "text/plain".into(),
        body: vec![b'a'; 4096],
        www_authenticate: None,
        extra_headers: Vec::new(),
    };
    let git_req = HttpRequest::new("GET", "/repo.git/info/refs", "", Vec::new())
        .with_header("Accept-Encoding", "gzip");
    maybe_gzip_response(&mut git_resp, &git_req);
    assert!(
        !git_resp
            .extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
    );
}

fn seed_serve_repo() -> (TempDir, arks_oid::Oid) {
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_store::{ObjectFormat, ObjectStore};
    let dir = TempDir::new().unwrap();
    let git = dir.path();
    std::fs::create_dir_all(git.join("objects")).unwrap();
    std::fs::create_dir_all(git.join("refs/heads")).unwrap();
    std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    std::fs::write(
        git.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
    )
    .unwrap();
    let mut repo = Repository::open(git).unwrap();
    let blob = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"hello h2 + ipv6\n".to_vec()),
        )
        .unwrap();
    let tree = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: "README.md".into(),
        oid: blob,
    }])
    .unwrap();
    let tree_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
        )
        .unwrap();
    let sig = Signature {
        name: "arks".into(),
        email: "arks@example.invalid".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: Vec::new(),
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "serve init\n".into(),
    };
    let commit_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &commit_oid, None)
        .unwrap();
    (dir, commit_oid)
}

#[test]
fn http1_chunked_request_body_decodes_v2_ls_refs_and_preserves_keep_alive() {
    let (dir, commit_oid) = seed_serve_repo();
    let (addr, stop, handle) = spawn_loopback(dir.path().to_path_buf()).unwrap();

    let ls_req = arks_protocol::encode_v2_ls_refs(&arks_protocol::V2LsRefsRequest {
        symrefs: true,
        ..Default::default()
    })
    .unwrap();
    let mid = ls_req.len() / 2;
    let mut wire = format!(
        "POST /git-upload-pack HTTP/1.1\r\nHost: {addr}\r\n\
         Content-Type: application/x-git-upload-pack-request\r\n\
         Git-Protocol: version=2\r\n\
         Transfer-Encoding: chunked\r\n\
         Connection: keep-alive\r\n\r\n"
    )
    .into_bytes();
    wire.extend_from_slice(format!("{:x}\r\n", mid).as_bytes());
    wire.extend_from_slice(&ls_req[..mid]);
    wire.extend_from_slice(b"\r\n");
    wire.extend_from_slice(format!("{:x}\r\n", ls_req.len() - mid).as_bytes());
    wire.extend_from_slice(&ls_req[mid..]);
    wire.extend_from_slice(b"\r\n0\r\n\r\n");
    // Pipeline a second Keep-Alive request immediately on the same socket.
    wire.extend_from_slice(
        format!("GET /livez HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(),
    );

    let mut sock = TcpStream::connect(addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    sock.write_all(&wire).unwrap();
    let mut resp = Vec::new();
    sock.read_to_end(&mut resp).unwrap();
    let text = String::from_utf8_lossy(&resp);
    assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
    assert!(text.contains(&commit_oid.to_hex()), "{text}");
    assert!(text.contains("{\"status\":\"alive\"}"), "{text}");

    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();
}

/// Serves `dir` on a port of `::1` that is its own: the address, the flag that stops it and its
/// thread.
///
/// Another program can take a free port before the server binds it. Then, and only then, the
/// server is started again. Only a server that has its port empties `rebind_desired`, and the
/// address there is the one it has.
fn serve_on_ipv6(
    dir: &std::path::Path,
) -> (
    SocketAddr,
    Arc<AtomicBool>,
    thread::JoinHandle<Result<(), ServerError>>,
) {
    for _ in 0..5 {
        let probe = TcpListener::bind("[::1]:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        let slot = Arc::new(std::sync::Mutex::new(Some(address)));
        let opts = ServeHttpOptions {
            rebind_desired: Some(slot.clone()),
            ..ServeHttpOptions::default()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, stop2) = (dir.to_path_buf(), stop.clone());
        let handle = thread::spawn(move || serve_http_with_opts(dir, address, stop2, opts));
        let end = Instant::now() + Duration::from_secs(5);
        while slot.lock().unwrap().is_some() && !handle.is_finished() {
            assert!(
                Instant::now() < end,
                "the server on {address} does not listen"
            );
            thread::sleep(Duration::from_millis(10));
        }
        if slot.lock().unwrap().is_none() {
            return (address, stop, handle);
        }
        let why = handle.join().unwrap().unwrap_err().to_string();
        // Windows words the reason in the language of the system.
        let is_lost = why.contains("Address already in use") || why.contains("(os error 10048)");
        assert!(is_lost, "{why}");
    }
    panic!("the server lost its port 5 times");
}

#[test]
fn ipv6_loopback_listener_serves_smart_http_v2() {
    let (dir, commit_oid) = seed_serve_repo();
    let v6_addr: SocketAddr = arks_net::ipv6::parse_listen_addr("[::1]:0").unwrap();
    match TcpListener::bind(v6_addr) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => return,
        Err(e) => panic!("unexpected IPv6 bind error: {e}"),
    }
    let (bound, stop, handle) = serve_on_ipv6(dir.path());
    let mut sock = TcpStream::connect(bound).expect("connect to [::1]");
    sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let req = format!(
        "GET /info/refs?service=git-upload-pack HTTP/1.1\r\n\
         Host: [::1]:{}\r\nGit-Protocol: version=2\r\nConnection: close\r\n\r\n",
        bound.port()
    );
    sock.write_all(req.as_bytes()).unwrap();
    let mut resp = Vec::new();
    sock.read_to_end(&mut resp).unwrap();
    let text = String::from_utf8_lossy(&resp);
    assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
    assert!(text.contains("version 2"), "{text}");
    assert!(text.contains("object-info"), "{text}");

    // Also test h2c over IPv6 [::1]!
    let h2_url = format!("http://[::1]:{}/git-upload-pack", bound.port());
    let ls_req = arks_protocol::encode_v2_ls_refs(&arks_protocol::V2LsRefsRequest {
        symrefs: true,
        ..Default::default()
    })
    .unwrap();
    let h2_resp = arks_net::h2::h2_request_over_tcp_or_tls(
        &h2_url,
        &arks_net::HttpsPolicy::default(),
        "POST",
        &[
            (
                "content-type".into(),
                "application/x-git-upload-pack-request".into(),
            ),
            ("git-protocol".into(), "version=2".into()),
        ],
        &ls_req,
    )
    .unwrap();
    assert_eq!(h2_resp.status, 200);
    assert!(
        String::from_utf8_lossy(&h2_resp.body).contains(&commit_oid.to_hex()),
        "h2c over IPv6 must return commit OID"
    );

    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();
}

#[test]
fn h2c_and_tls_alpn_h2_serve_smart_http_v2_fetch() {
    let (dir, commit_oid) = seed_serve_repo();
    // 1. Cleartext h2c prior-knowledge over IPv4 loopback.
    let (addr, stop, handle) = spawn_loopback(dir.path().to_path_buf()).unwrap();
    let base_h2c = format!("http://{addr}");
    let policy = arks_net::HttpsPolicy::default();
    let ad_resp = arks_net::h2::h2_request_over_tcp_or_tls(
        &format!("{base_h2c}/info/refs?service=git-upload-pack"),
        &policy,
        "GET",
        &[("git-protocol".into(), "version=2".into())],
        &[],
    )
    .unwrap();
    assert_eq!(ad_resp.status, 200);
    assert!(String::from_utf8_lossy(&ad_resp.body).contains("version 2"));

    let fetch_req = arks_protocol::encode_v2_fetch(&arks_protocol::V2FetchRequest {
        wants: vec![commit_oid.to_hex()],
        done: true,
        ..Default::default()
    })
    .unwrap();
    let fetch_resp = arks_net::h2::h2_request_over_tcp_or_tls(
        &format!("{base_h2c}/git-upload-pack"),
        &policy,
        "POST",
        &[
            (
                "content-type".into(),
                "application/x-git-upload-pack-request".into(),
            ),
            ("git-protocol".into(), "version=2".into()),
        ],
        &fetch_req,
    )
    .unwrap();
    assert_eq!(fetch_resp.status, 200);
    let parsed = arks_protocol::parse_v2_fetch_sections(&fetch_resp.body).unwrap();
    let decoded =
        arks_pack::DecodedPack::decode(&parsed.packfile, arks_store::ObjectFormat::Sha1).unwrap();
    assert!(decoded.objects.iter().any(|o| o.oid == commit_oid));

    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();

    // 2. TLS ALPN `h2` over rustls with fresh self-signed cert.
    let pem_dir = TempDir::new().unwrap();
    let ck =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .unwrap();
    let crt_path = pem_dir.path().join("cert.pem");
    let key_path = pem_dir.path().join("key.pem");
    std::fs::write(&crt_path, ck.cert.pem()).unwrap();
    std::fs::write(&key_path, ck.key_pair.serialize_pem()).unwrap();
    let tls_cfg = crate::tls::load_server_config(&crt_path, &key_path).unwrap();
    let opts = ServeHttpOptions {
        tls: Some(tls_cfg),
        ..Default::default()
    };
    let (tls_addr, tls_stop, tls_handle) =
        spawn_loopback_with_opts(dir.path().to_path_buf(), opts).unwrap();

    let mut tls_policy = arks_net::HttpsPolicy::default();
    tls_policy.add_ca_file(crt_path);
    let tls_url = format!("https://127.0.0.1:{}/git-upload-pack", tls_addr.port());
    let tls_fetch = arks_net::h2::h2_request_over_tcp_or_tls(
        &tls_url,
        &tls_policy,
        "POST",
        &[
            (
                "content-type".into(),
                "application/x-git-upload-pack-request".into(),
            ),
            ("git-protocol".into(), "version=2".into()),
        ],
        &fetch_req,
    )
    .unwrap();
    assert_eq!(tls_fetch.status, 200);
    assert!(tls_fetch.header("strict-transport-security").is_some());
    let parsed_tls = arks_protocol::parse_v2_fetch_sections(&tls_fetch.body).unwrap();
    let decoded_tls =
        arks_pack::DecodedPack::decode(&parsed_tls.packfile, arks_store::ObjectFormat::Sha1)
            .unwrap();
    assert!(decoded_tls.objects.iter().any(|o| o.oid == commit_oid));

    tls_stop.store(true, Ordering::SeqCst);
    tls_handle.join().unwrap().unwrap();
}

#[test]
fn the_header_of_git_lfs_authenticate_opens_batch_and_objects() {
    use crate::web_ui::store::{ForgeStore, UserAccount};
    let root = TempDir::new().unwrap();
    let repo = root.path().join("r.git");
    seed_empty_bare(&repo);
    seed_empty_bare(&root.path().join("other.git"));
    for name in ["r.git", "other.git"] {
        let dir = root.path().join(name);
        let mut store = ForgeStore::load(&dir);
        store.visibility = "private".into();
        store.users.push(UserAccount {
            username: "u".into(),
            password_hash: "x".into(),
            role: "maintainer".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.save(&dir).unwrap();
    }
    let payload = "hello\n";
    let oid: String = Sha256::digest(payload)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let id = std::process::id();
    let (download, upload) = (
        format!("arks_lfs_serve_test_down_{id}"),
        format!("arks_lfs_serve_test_up_{id}"),
    );
    crate::lfs_ssh::register_ssh_lfs_token_for_user(download.clone(), &repo, false, 600, Some("u"));
    crate::lfs_ssh::register_ssh_lfs_token_for_user(upload.clone(), &repo, true, 600, Some("u"));

    for (multi_repo_root, basic) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut opts = ServeHttpOptions {
            basic_auth: basic.then(|| BasicAuthConfig::single("admin", "pw")),
            multi_repo_root,
            ..ServeHttpOptions::default()
        };
        if multi_repo_root {
            let pages = crate::web_ui::multi_repo_page_handler_full;
            opts.pages = Some(pages(root.path(), false, false, false, basic));
        }
        let served = if multi_repo_root { root.path() } else { &repo };
        let (addr, stop, handle) = spawn_loopback_with_opts(served.to_path_buf(), opts).unwrap();
        let ask = |method: &str, path: &str, token: Option<&str>, body: &str| -> (u16, String) {
            let auth = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
            let answer = raw_http_exchange(
                addr,
                &format!(
                    "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{auth}Content-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                ),
            );
            let code = answer.split(' ').nth(1).and_then(|c| c.parse().ok());
            (code.unwrap_or(0), answer)
        };
        let what = format!("--root {multi_repo_root}, --basic-auth {basic}");
        let batch = |operation: &str| {
            format!(
                r#"{{"operation":"{operation}","objects":[{{"oid":"{oid}","size":{}}}]}}"#,
                payload.len()
            )
        };
        let lfs = "/r.git/info/lfs";
        let batch_path = format!("{lfs}/objects/batch");
        let (down, up) = (Some(download.as_str()), Some(upload.as_str()));
        let (code, text) = ask("POST", &batch_path, up, &batch("upload"));
        assert_eq!(code, 200, "{what}: {text}");
        assert!(text.contains(&oid), "{what}: {text}");
        let object = format!("{lfs}/objects/{oid}");
        assert_eq!(ask("PUT", &object, up, payload).0, 200, "{what}");
        for token in [down, up] {
            let (code, text) = ask("POST", &batch_path, token, &batch("download"));
            assert_eq!(code, 200, "{what}: {text}");
            assert!(text.contains(&oid), "{what}: {text}");
            assert!(
                ask("GET", &object, token, "").1.ends_with(payload),
                "{what}"
            );
        }
        // The header holds for the operation and the repository that it was made for.
        assert_eq!(
            ask("POST", &batch_path, down, &batch("upload")).0,
            401,
            "{what}"
        );
        assert_eq!(ask("PUT", &object, down, payload).0, 401, "{what}");
        assert_eq!(
            ask("POST", &batch_path, None, &batch("download")).0,
            401,
            "{what}"
        );
        let unknown = Some("arks_lfs_serve_test_unknown");
        assert_eq!(
            ask("POST", &batch_path, unknown, &batch("download")).0,
            401,
            "{what}"
        );
        if multi_repo_root {
            let other = "/other.git/info/lfs/objects/batch";
            assert_eq!(ask("POST", other, up, &batch("download")).0, 401, "{what}");
        }

        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap().unwrap();
    }
}

#[test]
fn the_default_address_for_lfs_is_the_one_of_the_http_listener() {
    let at = |addr: &str, tls| Some((addr.parse::<SocketAddr>().unwrap(), tls));
    let reached = Some("192.0.2.7".parse::<IpAddr>().unwrap());
    for (known, reached, url) in [
        (
            at("127.0.0.1:8081", false),
            reached,
            "http://127.0.0.1:8081",
        ),
        (at("0.0.0.0:8443", true), reached, "https://192.0.2.7:8443"),
        (at("0.0.0.0:8080", false), None, "http://127.0.0.1:8080"),
        (at("[::1]:8080", false), None, "http://[::1]:8080"),
        (None, None, "http://127.0.0.1:8080"),
    ] {
        assert_eq!(http_base_url_of(known, reached), url);
    }
}
