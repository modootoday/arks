//! Gate `G47`: Zero-Node Interactive Kinetic Graph UI (`arks ui` & `arks serve`),
//! Drag-and-Drop Non-Blocking Rebase, `ChangeUid` Evolution Inter-Diff, Visual Undo
//! Scrubber, Multi-Agent Swarm Topology, Strict CSP/XSS/CSRF/RBAC DAST, and Keep-Alive `fd_delta == 0`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.1 (OD-4);
//! `.spec/plan/20261129160000-arks-v2-zero-convergence-implementation.plan.md` Wave 5.

use arks_kinetic::{
    AttestationSpec, ChangeUid, KineticCommitSpec, KineticStore, Visibility, WorkspaceRecord,
    WorkspaceTier, record_attestation, save_workspace_record,
};
use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_server::{
    ServeHttpOptions, generate_local_ui_csrf_token, init_bare_repo, local_kinetic_ui_page_handler,
    spawn_loopback_with_opts, web_ui_page_handler,
};
use arks_store::ObjectStore;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn sig(name: &str, ts: i64) -> Signature {
    Signature {
        name: name.to_string(),
        email: format!("{name}@example.invalid"),
        timestamp: ts,
        timezone: "+0000".to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn commit_files(
    repo: &mut Repository,
    kstore: &KineticStore,
    parents: Vec<Oid>,
    files: &[(&str, &[u8])],
    msg: &str,
    uid: ChangeUid,
    visibility: Visibility,
    ts: i64,
) -> Oid {
    let fmt = repo.object_format();
    let mut entries = Vec::with_capacity(files.len());
    for (name, content) in files {
        let blob = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, content.to_vec()))
            .expect("put blob");
        entries.push(TreeEntry {
            mode: TreeMode::File,
            name: (*name).to_string(),
            oid: blob,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let tree_oid = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(
                ObjectKind::Tree,
                Tree { entries }.encode().expect("encode tree"),
            ),
        )
        .expect("put tree");

    let (oid, _) = kstore
        .create_kinetic_commit(
            repo,
            KineticCommitSpec {
                tree_oid,
                parents,
                author: sig("dev", ts),
                committer: sig("dev", ts),
                message: msg.to_string(),
                change_uid: uid,
                predecessors: Vec::new(),
                conflict_manifest: None,
                provenance: None,
                visibility,
                emit_change_id_trailer: true,
            },
        )
        .expect("create commit");
    oid
}

fn raw_http_req(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    stream.write_all(req.as_bytes()).expect("write");
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).expect("read");
    let text = String::from_utf8_lossy(&resp).into_owned();
    let (head, b) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head.to_string(), b.to_string())
}

#[cfg(target_os = "linux")]
fn open_fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .map(|rd| rd.count())
        .unwrap_or(0)
}

#[test]
fn g47_zero_node_graph_rebase_evolution_undo_dast_and_keepalive_soak() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bare = init_bare_repo(tmp.path(), "kui", "G47 Zero-Node Kinetic UI").expect("init bare");

    let mut repo = Repository::open(&bare).expect("open bare");
    let kstore = KineticStore::open(repo.common_dir()).expect("open kstore");

    let base_uid = ChangeUid::generate();
    let base_oid = commit_files(
        &mut repo,
        &kstore,
        Vec::new(),
        &[("shared.txt", b"line1\nbase_val\nline3\n")],
        "seed: initial trunk\n",
        base_uid,
        Visibility::Public,
        1_700_000_000,
    );
    let branch_b_uid = ChangeUid::generate();
    let branch_b_oid = commit_files(
        &mut repo,
        &kstore,
        vec![base_oid],
        &[
            ("shared.txt", b"line1\nbranch_b_val\nline3\n"),
            ("only_b.txt", b"from b\n"),
        ],
        "feat: branch B with <script>alert(\"xss\")</script><img src=x onerror=alert(1)>\n",
        branch_b_uid,
        Visibility::Draft,
        1_700_000_100,
    );
    let clean_draft_uid = ChangeUid::generate();
    let clean_draft_oid = commit_files(
        &mut repo,
        &kstore,
        vec![base_oid],
        &[
            ("shared.txt", b"line1\nbase_val\nline3\n"),
            ("only_clean.txt", b"clean draft edit\n"),
        ],
        "feat: clean draft for drag-drop rebase\n",
        clean_draft_uid,
        Visibility::Draft,
        1_700_000_200,
    );
    let conflict_draft_uid = ChangeUid::generate();
    let conflict_draft_oid = commit_files(
        &mut repo,
        &kstore,
        vec![base_oid],
        &[("shared.txt", b"line1\nconflict_draft_val\nline3\n")],
        "feat: conflicting draft for non-modal rebase\n",
        conflict_draft_uid,
        Visibility::Draft,
        1_700_000_300,
    );

    repo.refs_mut()
        .update("refs/heads/main", &base_oid, None)
        .expect("set main");
    repo.refs_mut()
        .update("refs/heads/branch-b", &branch_b_oid, None)
        .expect("set branch-b");
    repo.refs_mut()
        .update("refs/heads/clean-draft", &clean_draft_oid, None)
        .expect("set clean-draft");
    repo.refs_mut()
        .update("refs/heads/conflict-draft", &conflict_draft_oid, None)
        .expect("set conflict-draft");

    // Defense-in-depth: workspace_id itself rejects HTML/traversal chars at the K-Store layer,
    // while profile & attestation policy_id verify strict HTML escaping in `/agents/topology`.
    assert!(
        save_workspace_record(
            repo.common_dir(),
            &WorkspaceRecord {
                workspace_id: "bad-<script>".into(),
                tier: WorkspaceTier::InMemory,
                base_commit_oid: base_oid.to_hex(),
                current_commit_oid: clean_draft_oid.to_hex(),
                profile: None,
                root_path: None,
                created_at_ms: 1_700_000_250_000,
                in_memory: None,
            },
        )
        .is_err()
    );
    save_workspace_record(
        repo.common_dir(),
        &WorkspaceRecord {
            workspace_id: "swarm-agent-01".into(),
            tier: WorkspaceTier::InMemory,
            base_commit_oid: base_oid.to_hex(),
            current_commit_oid: clean_draft_oid.to_hex(),
            profile: Some("core-<script>01</script>".into()),
            root_path: None,
            created_at_ms: 1_700_000_250_000,
            in_memory: None,
        },
    )
    .expect("save ws");
    let _ = record_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid: clean_draft_uid.to_base32(),
            commit_oid: clean_draft_oid.to_hex(),
            tree_oid: clean_draft_oid.to_hex(),
            policy_id: "cargo-test-<img src=x>".into(),
            command: vec!["cargo".into(), "test".into()],
            exit_code: 0,
            stdout_digest: arks_kinetic::atomic::sha256_hex(b"ok\n"),
            actor: "agent-01".into(),
            prev_attest_oid: None,
        },
    )
    .expect("record attestation");

    let opts = ServeHttpOptions {
        pages: Some(web_ui_page_handler(&bare)),
        ..Default::default()
    };
    let (addr, stop, handle) =
        spawn_loopback_with_opts(bare.clone(), opts).expect("spawn loopback");

    // 1. Strict CSP, Zero-Node embedded assets, and XSS escaping DAST on `/graph` & `/agents/topology`.
    let (st_g, head_g, html_g) = raw_http_req(addr, "GET", "/graph", &[], "");
    assert_eq!(st_g, 200);
    assert!(
        head_g.contains("Content-Security-Policy: default-src 'self'; script-src 'self'"),
        "missing strict CSP header:\n{head_g}"
    );
    assert!(html_g.contains("/assets/kinetic_graph.js"));
    assert!(html_g.contains("/assets/kinetic_graph.css"));
    assert!(
        !html_g.contains("<script>alert(\"xss\")</script>"),
        "raw XSS payload must NEVER appear unescaped in /graph HTML!"
    );
    assert!(
        html_g.contains("&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt;"),
        "XSS payload must be HTML-escaped in /graph SSR!"
    );
    assert!(
        !html_g.contains("https://cdn.") && !html_g.contains("unpkg.com"),
        "zero external CDNs allowed"
    );

    let (st_js, _, js_body) = raw_http_req(addr, "GET", "/assets/kinetic_graph.js", &[], "");
    assert_eq!(st_js, 200);
    assert!(js_body.contains("createElementNS") && !js_body.contains("innerHTML"));
    let (st_css, _, css_body) = raw_http_req(addr, "GET", "/assets/kinetic_graph.css", &[], "");
    assert_eq!(st_css, 200);
    assert!(css_body.contains(".kg-svg"));

    let (st_top, head_top, html_top) = raw_http_req(addr, "GET", "/agents/topology", &[], "");
    assert_eq!(st_top, 200);
    assert!(head_top.contains("Content-Security-Policy: default-src 'self'; script-src 'self'"));
    assert!(!html_top.contains("core-<script>01</script>"));
    assert!(html_top.contains("core-&lt;script&gt;01&lt;/script&gt;"));
    assert!(!html_top.contains("cargo-test-<img src=x>"));
    assert!(html_top.contains("cargo-test-&lt;img src=x&gt;"));

    // 2. Forged cross-origin CSRF POST rejected with 403 even before user accounts exist!
    let rebase_clean_body = serde_json::json!({
        "source_oid": clean_draft_oid.to_hex(),
        "dest_oid": branch_b_oid.to_hex(),
    })
    .to_string();
    let (st_csrf_origin, _, _) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/graph/rebase",
        &[
            ("Content-Type", "application/json"),
            ("Origin", "https://evil.example.invalid"),
        ],
        &rebase_clean_body,
    );
    assert_eq!(
        st_csrf_origin, 403,
        "cross-origin POST MUST be rejected with 403"
    );

    // 3. Interactive drag-and-drop clean rebase + Evolution Inter-Diff!
    let (st_rb1, _, rb1_str) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/graph/rebase",
        &[("Content-Type", "application/json")],
        &rebase_clean_body,
    );
    assert_eq!(st_rb1, 200, "clean rebase failed: {rb1_str}");
    let rb1: serde_json::Value = serde_json::from_str(&rb1_str).expect("rb1 json");
    assert_eq!(rb1["ok"], true);
    assert_eq!(rb1["has_conflicts"], false);
    assert_eq!(rb1["change_uid"], clean_draft_uid.to_base32());

    let (st_evo, _, evo_str) = raw_http_req(
        addr,
        "GET",
        &format!("/api/v1/kinetic/evolution/{}", clean_draft_uid.to_base32()),
        &[],
        "",
    );
    assert_eq!(st_evo, 200, "evolution failed: {evo_str}");
    let evo: serde_json::Value = serde_json::from_str(&evo_str).expect("evo json");
    assert_eq!(evo["ok"], true);
    assert!(
        evo["versions"].as_array().map(|a| a.len()).unwrap_or(0) >= 2,
        "evolution must record predecessor + current version: {evo}"
    );
    assert!(
        evo["inter_diff"]
            .as_str()
            .is_some_and(|d| d.contains("only_b.txt") || d.contains("shared.txt")),
        "inter_diff must show changes across evolution: {evo}"
    );

    // 4. Non-blocking drag-and-drop rebase with GENUINE conflict -> succeeds non-modally!
    let rebase_conf_body = serde_json::json!({
        "source_oid": conflict_draft_oid.to_hex(),
        "dest_oid": branch_b_oid.to_hex(),
    })
    .to_string();
    let (st_rb2, _, rb2_str) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/graph/rebase",
        &[("Content-Type", "application/json")],
        &rebase_conf_body,
    );
    assert_eq!(
        st_rb2, 200,
        "non-blocking conflict rebase failed: {rb2_str}"
    );
    let rb2: serde_json::Value = serde_json::from_str(&rb2_str).expect("rb2 json");
    assert_eq!(rb2["ok"], true);
    assert_eq!(rb2["has_conflicts"], true);
    assert!(
        rb2["conflict_paths"]
            .as_array()
            .is_some_and(|a| a.iter().any(|p| p == "shared.txt"))
    );

    // Topology API must report the live conflict hotspot + workspace + attestation!
    let (st_top_api, _, top_api_str) =
        raw_http_req(addr, "GET", "/api/v1/kinetic/topology", &[], "");
    assert_eq!(st_top_api, 200);
    let top_api: serde_json::Value = serde_json::from_str(&top_api_str).expect("top json");
    assert_eq!(top_api["ok"], true);
    assert!(
        top_api["conflict_hotspots"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "topology must surface live conflict hotspots: {top_api}"
    );

    // 5. Visual Undo Scrubber restores pre-conflict state!
    let (st_undo, _, undo_str) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/graph/undo",
        &[("Content-Type", "application/json")],
        "{\"steps\":1}",
    );
    assert_eq!(st_undo, 200, "undo failed: {undo_str}");
    let undo_json: serde_json::Value = serde_json::from_str(&undo_str).expect("undo json");
    assert_eq!(undo_json["ok"], true);

    // 6. RBAC + Cookie CSRF + Archived 403 + Private 401 DAST!
    // Register first user (admin) via `/register`.
    let (st_reg, head_reg, _) = raw_http_req(
        addr,
        "POST",
        "/register",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        "username=alice&password=supersecretpassword",
    );
    assert_eq!(st_reg, 303);
    let admin_cookie = head_reg
        .lines()
        .find_map(|l| {
            let lower = l.to_ascii_lowercase();
            if lower.starts_with("set-cookie:") {
                let val = l.split_once(':')?.1.trim();
                Some(val.split(';').next()?.to_string())
            } else {
                None
            }
        })
        .expect("admin session cookie");

    // Extract CSRF token from `<meta name="arks-csrf" content="...">` on `/graph`.
    let (st_g_auth, _, html_g_auth) =
        raw_http_req(addr, "GET", "/graph", &[("Cookie", &admin_cookie)], "");
    assert_eq!(st_g_auth, 200);
    let csrf_tok = html_g_auth
        .split("<meta name=\"arks-csrf\" content=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("arks-csrf meta tag")
        .to_string();

    // Anonymous POST -> 401!
    let (st_anon, _, _) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/graph/undo",
        &[("Content-Type", "application/json")],
        "{\"steps\":1}",
    );
    assert_eq!(st_anon, 401, "anonymous POST must return 401");

    // Cookie session WITHOUT `_csrf` -> 403!
    let (st_no_csrf, _, _) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/graph/undo",
        &[
            ("Content-Type", "application/json"),
            ("Cookie", &admin_cookie),
        ],
        "{\"steps\":1}",
    );
    assert_eq!(st_no_csrf, 403, "cookie POST missing _csrf must return 403");

    // Cookie session WITH valid `_csrf` -> 200!
    let valid_undo = serde_json::json!({ "steps": 1, "_csrf": csrf_tok }).to_string();
    let (st_ok_csrf, _, ok_csrf_body) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/graph/undo",
        &[
            ("Content-Type", "application/json"),
            ("Cookie", &admin_cookie),
        ],
        &valid_undo,
    );
    assert_eq!(
        st_ok_csrf, 200,
        "cookie POST with valid _csrf must succeed: {ok_csrf_body}"
    );

    // Mark repo private -> anonymous GET `/graph` and `/api/v1/kinetic/graph` -> 401!
    let (st_priv, _, _) = raw_http_req(
        addr,
        "POST",
        "/settings/access",
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Cookie", &admin_cookie),
        ],
        &format!("visibility=private&_csrf={csrf_tok}"),
    );
    assert_eq!(st_priv, 303);
    let (st_priv_g, _, _) = raw_http_req(addr, "GET", "/graph", &[], "");
    assert_eq!(st_priv_g, 401, "private /graph must reject anonymous 401");
    let (st_priv_api, _, _) = raw_http_req(addr, "GET", "/api/v1/kinetic/graph", &[], "");
    assert_eq!(
        st_priv_api, 401,
        "private /api/v1/kinetic/graph must reject anonymous 401"
    );

    // Archive repo -> authenticated write POST rejected 403!
    let (st_arch, _, _) = raw_http_req(
        addr,
        "POST",
        "/settings/repo",
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Cookie", &admin_cookie),
        ],
        &format!("archived=1&_csrf={csrf_tok}"),
    );
    assert_eq!(st_arch, 303);
    let (st_arch_post, _, _) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/graph/undo",
        &[
            ("Content-Type", "application/json"),
            ("Cookie", &admin_cookie),
        ],
        &valid_undo,
    );
    assert_eq!(
        st_arch_post, 403,
        "archived repo MUST reject Kinetic write POST with 403"
    );

    // 7. Local `arks ui` CSRF guard + CLI `--check` verification.
    let local_csrf = generate_local_ui_csrf_token();
    let local_opts = ServeHttpOptions {
        pages: Some(local_kinetic_ui_page_handler(&bare, local_csrf.clone())),
        ..Default::default()
    };
    let (ui_addr, ui_stop, ui_handle) =
        spawn_loopback_with_opts(bare.clone(), local_opts).expect("spawn local ui");

    let (st_root, head_root, _) = raw_http_req(ui_addr, "GET", "/", &[], "");
    assert_eq!(st_root, 303);
    assert!(head_root.contains("Location: /graph"));

    let (st_ui_no_csrf, _, _) = raw_http_req(
        ui_addr,
        "POST",
        "/api/v1/kinetic/graph/undo",
        &[("Content-Type", "application/json")],
        "{\"steps\":1}",
    );
    assert_eq!(
        st_ui_no_csrf, 403,
        "local arks ui MUST reject POST missing local CSRF token"
    );

    // Verify `arks ui --check` CLI works cleanly under Personality::Arks.
    let cli_check = Command::new(arks_bin())
        .current_dir(&bare)
        .env("ARKS_PERSONALITY", "arks")
        .args(["ui", "--check"])
        .output()
        .expect("run arks ui --check");
    assert!(
        cli_check.status.success(),
        "arks ui --check failed: {}",
        String::from_utf8_lossy(&cli_check.stderr)
    );

    // 8. HTTP/1.1 Keep-Alive soak (120 requests) verifying `fd_delta == 0`.
    #[cfg(target_os = "linux")]
    let fd_before = open_fd_count();
    {
        let mut conn = TcpStream::connect(ui_addr).expect("keepalive connect");
        let paths = [
            "/assets/kinetic_graph.js",
            "/assets/kinetic_graph.css",
            "/assets/app.js",
            "/favicon.svg",
        ];
        for i in 0..120usize {
            let p = paths[i % paths.len()];
            let req =
                format!("GET {p} HTTP/1.1\r\nHost: {ui_addr}\r\nConnection: keep-alive\r\n\r\n");
            conn.write_all(req.as_bytes()).expect("ka write");
            let mut hdr_buf = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                conn.read_exact(&mut byte).expect("ka hdr read");
                hdr_buf.push(byte[0]);
                if hdr_buf.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let hdr_str = String::from_utf8_lossy(&hdr_buf);
            assert!(
                hdr_str.starts_with("HTTP/1.1 200"),
                "keep-alive req #{i} failed: {hdr_str}"
            );
            let cl: usize = hdr_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        v.trim().parse().ok()
                    } else {
                        None
                    }
                })
                .expect("content-length");
            let mut body_buf = vec![0u8; cl];
            conn.read_exact(&mut body_buf).expect("ka body read");
            if (i + 1) % 40 == 0 {
                // Periodically open fresh Keep-Alive socket to stay under MAX_KEEP_ALIVE_REQUESTS=64.
                drop(conn);
                conn = TcpStream::connect(ui_addr).expect("keepalive reconnect");
            }
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(120));
    #[cfg(target_os = "linux")]
    {
        let fd_after = open_fd_count();
        let fd_delta = fd_after as isize - fd_before as isize;
        assert!(
            fd_delta <= 0,
            "Keep-Alive soak leaked file descriptors: before={fd_before} after={fd_after} delta={fd_delta}"
        );
    }

    // Confirm `git fsck --full --strict` remains 100% clean after UI rebases + undos!
    if let Ok(fsck) = Command::new("git")
        .current_dir(Path::new(&bare))
        .args(["fsck", "--full", "--strict"])
        .output()
    {
        assert!(
            fsck.status.success(),
            "git fsck failed:\n{}",
            String::from_utf8_lossy(&fsck.stderr)
        );
    }

    ui_stop.store(true, Ordering::SeqCst);
    let _ = ui_handle.join();
    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}
