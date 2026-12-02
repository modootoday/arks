//! Wave 7A (G68) Integrated Live-HTTP E2E Tests:
//! 1. SQLite WAL ForgeStore lossless migration + AEAD envelope-encrypted secrets.
//! 2. True streaming HTTP/1.1 LFS PUT/HEAD/GET (> 4 MiB) + S3 SigV4 presign roundtrip.
//! 3. Incremental trigram + Thompson NFA regex code search (`/api/v1/search/code` & `/search`).
//! 4. Sandboxed CI runner capabilities, DAG/matrix, pull runner lifecycle, artifacts, cache & ES256 OIDC.
//! 5. Speculative rolling merge queue with conflict ejection and atomic ref landing.

#![forbid(unsafe_code)]

use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_server::lfs_s3::{S3PresignConfig, presign_s3_url, verify_presigned_s3_query};
use arks_server::web_ui::ci_runner::verify_job_oidc_token_with_jwks;
use arks_server::web_ui::store::{ForgeStore, PullRequestRecord, active_forge_dir};
use arks_server::{ServeHttpOptions, spawn_loopback_with_opts, web_ui_page_handler_with_actions};
use arks_store::ObjectStore as _;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tempfile::TempDir;

fn init_bare_repo(root: &Path) -> Repository {
    fs::create_dir_all(root.join("objects")).unwrap();
    fs::create_dir_all(root.join("refs/heads")).unwrap();
    fs::write(root.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(root.join("config"), b"[core]\n\tbare = true\n").unwrap();
    Repository::open(root).unwrap()
}

fn commit_files(
    repo: &mut Repository,
    parents: Vec<Oid>,
    files: &[(&str, &[u8])],
    msg: &str,
) -> Oid {
    let fmt = repo.object_format();
    let mut entries = Vec::new();
    for (name, bytes) in files {
        let blob_oid = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, bytes.to_vec()))
            .unwrap();
        entries.push(TreeEntry {
            mode: TreeMode::File,
            name: (*name).into(),
            oid: blob_oid,
        });
    }
    let tree_bytes = Tree::new(entries).unwrap().encode().unwrap();
    let tree_oid = repo
        .store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Tree, tree_bytes))
        .unwrap();
    let sig = Signature {
        name: "g68-bot".into(),
        email: "g68-bot@local".into(),
        timestamp: 1_760_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents,
        author: sig.clone(),
        committer: sig,
        message: format!("{msg}\n"),
        gpgsig: None,
    };
    repo.store_mut()
        .put(
            fmt,
            &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
        )
        .unwrap()
}

fn http_req(
    addr: SocketAddr,
    method: &str,
    path_and_query: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let mut head = format!(
        "{method} {path_and_query} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    if !body.is_empty() {
        stream.write_all(body).unwrap();
    }
    stream.flush().unwrap();

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).unwrap();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let mut resp_headers = Vec::new();
    let mut content_len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if kl == "content-length" {
                content_len = val.parse::<usize>().ok();
            }
            resp_headers.push((kl, val));
        }
    }
    let mut resp_body = Vec::new();
    if method == "HEAD" {
        return (status, resp_headers, resp_body);
    }
    if let Some(len) = content_len {
        resp_body.resize(len, 0);
        reader.read_exact(&mut resp_body).unwrap();
    } else {
        reader.read_to_end(&mut resp_body).unwrap();
    }
    (status, resp_headers, resp_body)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn g68_live_http_sqlite_secrets_streaming_lfs_s3_search_ci_and_merge_queue() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("enterprise.git");
    let mut repo = init_bare_repo(&repo_dir);

    let base_oid = commit_files(
        &mut repo,
        vec![],
        &[
            (
                "lib.rs",
                b"pub fn compute_alpha(x: u64) -> u64 { x + 42 }\npub fn compute_beta() -> u64 { 7 }\n",
            ),
            ("shared.txt", b"line-1\nline-2\n"),
            ("README.md", b"# Enterprise Forge G68\n"),
        ],
        "initial commit",
    );
    repo.refs_mut()
        .update("refs/heads/main", &base_oid, None)
        .unwrap();

    // Branch 1: edits shared.txt + adds a.txt
    let b1_oid = commit_files(
        &mut repo,
        vec![base_oid],
        &[
            (
                "lib.rs",
                b"pub fn compute_alpha(x: u64) -> u64 { x + 42 }\npub fn compute_beta() -> u64 { 7 }\n",
            ),
            ("shared.txt", b"line-1-from-pr1\nline-2\n"),
            ("README.md", b"# Enterprise Forge G68\n"),
            ("a.txt", b"added-by-pr1\n"),
        ],
        "pr1 update",
    );
    repo.refs_mut()
        .update("refs/heads/feat-1", &b1_oid, None)
        .unwrap();

    // Branch 2: conflicts with Branch 1 on shared.txt
    let b2_oid = commit_files(
        &mut repo,
        vec![base_oid],
        &[
            (
                "lib.rs",
                b"pub fn compute_alpha(x: u64) -> u64 { x + 42 }\npub fn compute_beta() -> u64 { 7 }\n",
            ),
            ("shared.txt", b"line-1-conflicting-pr2\nline-2\n"),
            ("README.md", b"# Enterprise Forge G68\n"),
        ],
        "pr2 conflict",
    );
    repo.refs_mut()
        .update("refs/heads/feat-2", &b2_oid, None)
        .unwrap();

    // Branch 3: independent file c.txt
    let b3_oid = commit_files(
        &mut repo,
        vec![base_oid],
        &[
            (
                "lib.rs",
                b"pub fn compute_alpha(x: u64) -> u64 { x + 42 }\npub fn compute_beta() -> u64 { 7 }\n",
            ),
            ("shared.txt", b"line-1\nline-2\n"),
            ("README.md", b"# Enterprise Forge G68\n"),
            ("c.txt", b"added-by-pr3\n"),
        ],
        "pr3 independent",
    );
    repo.refs_mut()
        .update("refs/heads/feat-3", &b3_oid, None)
        .unwrap();

    // 1. Seed a legacy store.json with a plaintext secret & 3 open PRs, verify lossless SQLite migration + zero plaintext on disk.
    let fdir = active_forge_dir(repo.common_dir());
    fs::create_dir_all(&fdir).unwrap();
    let secret_plaintext = "super-sensitive-g68-deploy-token-998877";
    let mut legacy = ForgeStore::default();
    legacy
        .action_secrets
        .insert("DEPLOY_KEY".into(), secret_plaintext.into());
    legacy.next_pr_number = 4;
    for (num, branch, title) in [
        (1, "feat-1", "PR 1 shared edit"),
        (2, "feat-2", "PR 2 conflicting edit"),
        (3, "feat-3", "PR 3 independent file"),
    ] {
        legacy.pull_requests.push(PullRequestRecord {
            number: num,
            title: title.into(),
            body: "wave7a".into(),
            author: "alice".into(),
            head_branch: branch.into(),
            base_branch: "main".into(),
            state: "open".into(),
            created_at: 1_760_000_000 + num as i64,
            draft: false,
            reviewers: Vec::new(),
            inline_comments: Vec::new(),
        });
    }
    fs::write(
        fdir.join("store.json"),
        serde_json::to_vec_pretty(&legacy).unwrap(),
    )
    .unwrap();

    let migrated = ForgeStore::load_shared(repo.common_dir());
    assert_eq!(
        migrated
            .action_secrets
            .get("DEPLOY_KEY")
            .map(String::as_str),
        Some(secret_plaintext)
    );
    assert!(fdir.join("store.db").is_file(), "store.db must exist");
    assert!(
        fdir.join("store.json.bak").is_file(),
        "store.json.bak must preserve pre-migration JSON"
    );
    let raw_db = fs::read(fdir.join("store.db")).unwrap();
    let raw_mirror = fs::read(fdir.join("store.json")).unwrap();
    assert!(
        !raw_db
            .windows(secret_plaintext.len())
            .any(|w| w == secret_plaintext.as_bytes()),
        "raw store.db leaked plaintext secret"
    );
    assert!(
        !raw_mirror
            .windows(secret_plaintext.len())
            .any(|w| w == secret_plaintext.as_bytes()),
        "sanitized store.json mirror leaked plaintext secret"
    );

    // Spawn live loopback HTTP server with Web UI + API + LFS streaming enabled.
    let opts = ServeHttpOptions {
        pages: Some(web_ui_page_handler_with_actions(&repo_dir, false)),
        ..ServeHttpOptions::default()
    };
    let (addr, stop, handle) = spawn_loopback_with_opts(repo_dir.clone(), opts).unwrap();

    // 2. Streaming LFS PUT / HEAD / GET over live HTTP (> 4 MiB) + S3 SigV4 presign roundtrip.
    let lfs_payload: Vec<u8> = (0..(4 * 1024 * 1024 + 1337))
        .map(|i| ((i * 31 + 7) & 0xff) as u8)
        .collect();
    let lfs_oid = sha256_hex(&lfs_payload);
    let lfs_path = format!("/info/lfs/objects/{lfs_oid}");
    let (st_put, _, _) = http_req(
        addr,
        "PUT",
        &lfs_path,
        &[("Content-Type", "application/octet-stream")],
        &lfs_payload,
    );
    assert_eq!(st_put, 200, "streaming LFS PUT failed");

    let (st_head, hdrs_head, _) = http_req(addr, "HEAD", &lfs_path, &[], &[]);
    assert_eq!(st_head, 200);
    let head_len = hdrs_head
        .iter()
        .find(|(k, _)| k == "content-length")
        .map(|(_, v)| v.as_str());
    assert_eq!(head_len, Some(lfs_payload.len().to_string().as_str()));

    let (st_get, _, got_bytes) = http_req(addr, "GET", &lfs_path, &[], &[]);
    assert_eq!(st_get, 200);
    assert_eq!(got_bytes.len(), lfs_payload.len());
    assert_eq!(sha256_hex(&got_bytes), lfs_oid);

    let s3_cfg = S3PresignConfig {
        endpoint: "http://127.0.0.1:9000".into(),
        bucket: "arks-lfs-test".into(),
        region: "us-east-1".into(),
        access_key_id: "AKIAEXAMPLEG68".into(),
        secret_access_key: "secret-key-example-g68".into(),
        session_token: None,
        key_prefix: "lfs".into(),
        expires_secs: 600,
        path_style: true,
    };
    let signed = presign_s3_url(&s3_cfg, "GET", &format!("objects/{lfs_oid}"), 1_760_000_000)
        .expect("S3 SigV4 presign");
    let (url_no_q, raw_query) = signed.href.split_once('?').unwrap();
    let req_path = url_no_q
        .strip_prefix("http://127.0.0.1:9000")
        .expect("expected path-style loopback S3 URL");
    verify_presigned_s3_query(
        &s3_cfg,
        "GET",
        req_path,
        raw_query,
        "127.0.0.1:9000",
        1_760_000_010,
    )
    .expect("S3 SigV4 verification must succeed");

    // 3. Incremental trigram + Thompson NFA regex search via REST API & Web UI `/search`.
    let (st_sc, _, body_sc) = http_req(
        addr,
        "GET",
        "/api/v1/search/code?q=compute_(alpha|beta)&regex=1&rev=main",
        &[],
        &[],
    );
    assert_eq!(st_sc, 200, "body={}", String::from_utf8_lossy(&body_sc));
    let sc_json: Value = serde_json::from_slice(&body_sc).unwrap();
    assert_eq!(sc_json["total_hits"].as_u64(), Some(2));
    assert_eq!(sc_json["hits"][0]["path"].as_str(), Some("lib.rs"));

    let (st_ui_s, _, body_ui_s) = http_req(addr, "GET", "/search?q=README&rev=main", &[], &[]);
    assert_eq!(st_ui_s, 200);
    let ui_s_txt = String::from_utf8_lossy(&body_ui_s);
    assert!(ui_s_txt.contains("README.md"));

    // 4. CI Runner API: capabilities, DAG plan, dispatch, pull runner lifecycle, artifact, cache, OIDC JWT + JWKS.
    let (st_cap, _, body_cap) = http_req(addr, "GET", "/api/v1/actions/capabilities", &[], &[]);
    assert_eq!(st_cap, 200);
    let cap_json: Value = serde_json::from_slice(&body_cap).unwrap();
    assert!(cap_json["ci_sandbox_namespace_available"].is_boolean());

    let wf_yaml = "jobs:\n  build:\n    strategy:\n      matrix:\n        os: [linux, macos]\n    steps:\n      - run: echo ${{ matrix.os }}\n  test:\n    needs: build\n    steps:\n      - run: echo test\n";
    let (st_disp, _, body_disp) = http_req(
        addr,
        "POST",
        "/api/v1/actions/runs/dispatch",
        &[("Content-Type", "application/json")],
        serde_json::to_vec(&json!({"workflow": "ci.yml", "yaml": wf_yaml}))
            .unwrap()
            .as_slice(),
    );
    assert_eq!(st_disp, 201, "body={}", String::from_utf8_lossy(&body_disp));
    let disp_json: Value = serde_json::from_slice(&body_disp).unwrap();
    let run_id = disp_json["run_id"].as_i64().unwrap();
    assert_eq!(disp_json["jobs"].as_array().unwrap().len(), 3);

    let (st_reg, _, body_reg) = http_req(
        addr,
        "POST",
        "/api/v1/actions/runners/register",
        &[("Content-Type", "application/json")],
        br#"{"name":"worker-1","labels":["linux"]}"#,
    );
    assert_eq!(st_reg, 201);
    let reg_json: Value = serde_json::from_slice(&body_reg).unwrap();
    let runner_tok = reg_json["runner"]["token"].as_str().unwrap().to_string();
    let runner_auth = format!("Bearer {runner_tok}");

    let (st_cl, _, body_cl) = http_req(
        addr,
        "POST",
        "/api/v1/actions/runners/claim",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &runner_auth),
        ],
        b"{}",
    );
    assert_eq!(st_cl, 200);
    let cl_json: Value = serde_json::from_slice(&body_cl).unwrap();
    let claimed_job_id = cl_json["job"]["job_id"].as_str().unwrap().to_string();

    // Per-job OIDC JWT mint + JWKS verification (must succeed while job is actively running & claimed by worker-1)
    let (st_jwks, _, body_jwks) = http_req(addr, "GET", "/api/v1/actions/oidc/jwks", &[], &[]);
    assert_eq!(st_jwks, 200);
    let jwks: Value = serde_json::from_slice(&body_jwks).unwrap();
    let (st_tok, _, body_tok) = http_req(
        addr,
        "POST",
        "/api/v1/actions/oidc/token",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &runner_auth),
        ],
        serde_json::to_vec(&json!({
            "run_id": run_id,
            "job_id": claimed_job_id,
            "workflow": "ci.yml",
            "repository": "acme/enterprise",
            "ref_name": "refs/heads/main",
            "sha": base_oid.to_hex(),
            "actor": "alice",
            "audience": "arks-registry"
        }))
        .unwrap()
        .as_slice(),
    );
    assert_eq!(st_tok, 200, "body={}", String::from_utf8_lossy(&body_tok));
    let tok_json: Value = serde_json::from_slice(&body_tok).unwrap();
    let jwt = tok_json["oidc"]["token"].as_str().unwrap();
    let issuer = tok_json["oidc"]["issuer"].as_str().unwrap();
    let claims = verify_job_oidc_token_with_jwks(jwt, &jwks, issuer, "arks-registry")
        .expect("ES256 job OIDC token must verify against JWKS");
    assert_eq!(claims["repository"].as_str(), Some("acme/enterprise"));

    // Spoofed Host header must never inject attacker origin into OIDC discovery issuer.
    let mut spoof_stream = TcpStream::connect(addr).unwrap();
    spoof_stream
        .write_all(
            b"GET /api/v1/actions/oidc/.well-known/openid-configuration HTTP/1.1\r\nHost: spoofed-origin.invalid\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    let mut spoof_raw = String::new();
    spoof_stream.read_to_string(&mut spoof_raw).unwrap();
    assert!(
        !spoof_raw.contains("spoofed-origin.invalid"),
        "spoofed Host leaked into OIDC discovery: {spoof_raw}"
    );

    // Artifact + Cache over HTTP while job is actively running
    let (st_art, _, body_art) = http_req(
        addr,
        "POST",
        "/api/v1/actions/artifacts",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &runner_auth),
        ],
        serde_json::to_vec(&json!({
            "run_id": run_id,
            "job_id": claimed_job_id,
            "name": "build.tar.gz",
            "data_b64": B64.encode(b"artifact-bytes-g68")
        }))
        .unwrap()
        .as_slice(),
    );
    assert_eq!(st_art, 201);
    let art_id = serde_json::from_slice::<Value>(&body_art).unwrap()["artifact"]["id"]
        .as_i64()
        .unwrap();
    let (st_dl, _, body_dl) = http_req(
        addr,
        "GET",
        &format!("/api/v1/actions/artifacts/{art_id}"),
        &[("Authorization", &runner_auth)],
        &[],
    );
    assert_eq!(st_dl, 200);
    assert_eq!(body_dl, b"artifact-bytes-g68");

    let (st_cs, _, _) = http_req(
        addr,
        "POST",
        "/api/v1/actions/cache",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &runner_auth),
        ],
        serde_json::to_vec(&json!({
            "key": "cargo-linux-v1",
            "restore_prefix": "cargo-linux-",
            "data_b64": B64.encode(b"cached-crate-index")
        }))
        .unwrap()
        .as_slice(),
    );
    assert_eq!(st_cs, 201);
    let (st_cr, _, body_cr) = http_req(
        addr,
        "GET",
        "/api/v1/actions/cache?key=cargo-linux-v2&prefix=cargo-linux-",
        &[("Authorization", &runner_auth)],
        &[],
    );
    assert_eq!(st_cr, 200);
    let cr_json: Value = serde_json::from_slice(&body_cr).unwrap();
    assert_eq!(cr_json["hit"].as_bool(), Some(true));
    assert_eq!(cr_json["exact_match"].as_bool(), Some(false));
    assert_eq!(
        B64.decode(cr_json["data_b64"].as_str().unwrap()).unwrap(),
        b"cached-crate-index"
    );

    let (st_comp, _, body_comp) = http_req(
        addr,
        "POST",
        "/api/v1/actions/runners/complete",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &runner_auth),
        ],
        serde_json::to_vec(&json!({
            "job_id": claimed_job_id,
            "exit_code": 0,
            "log": format!("token was {secret_plaintext} done")
        }))
        .unwrap()
        .as_slice(),
    );
    assert_eq!(st_comp, 200);
    let comp_json: Value = serde_json::from_slice(&body_comp).unwrap();
    let log_text = comp_json["job"]["log_text"].as_str().unwrap();
    assert!(!log_text.contains(secret_plaintext), "secret leaked in log");
    assert!(log_text.contains("***"));

    // Once completed, minting another OIDC token for the finished job must fail closed (403).
    let (st_tok_after, _, _) = http_req(
        addr,
        "POST",
        "/api/v1/actions/oidc/token",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &runner_auth),
        ],
        serde_json::to_vec(&json!({
            "run_id": run_id,
            "job_id": claimed_job_id,
            "workflow": "ci.yml",
            "repository": "acme/enterprise",
            "ref_name": "refs/heads/main",
            "sha": base_oid.to_hex(),
            "actor": "alice",
            "audience": "arks-registry"
        }))
        .unwrap()
        .as_slice(),
    );
    assert_eq!(st_tok_after, 403, "completed job must not mint OIDC tokens");

    // 5. Speculative Merge Queue over HTTP: enqueue PR #1, #2 (conflicts with #1), #3 (independent) -> tick!
    for pr in [1u64, 2, 3] {
        let (st_enq, _, body_enq) = http_req(
            addr,
            "POST",
            "/api/v1/merge-queue/enqueue",
            &[("Content-Type", "application/json")],
            serde_json::to_vec(&json!({"pr_number": pr, "required_checks": ["ci"]}))
                .unwrap()
                .as_slice(),
        );
        assert_eq!(
            st_enq,
            201,
            "enqueue pr {pr} failed: {}",
            String::from_utf8_lossy(&body_enq)
        );
    }

    // Empty tick body with non-empty required_checks must fail closed as pending (zero silent merges).
    let (st_pend, _, body_pend) = http_req(
        addr,
        "POST",
        "/api/v1/merge-queue/tick",
        &[("Content-Type", "application/json")],
        br#"{"target_branch":"main"}"#,
    );
    assert_eq!(st_pend, 200);
    let pend_json: Value = serde_json::from_slice(&body_pend).unwrap();
    assert_eq!(pend_json["merged_prs"], json!([]));
    assert_eq!(pend_json["testing_prs"], json!([1, 3]));
    assert_eq!(pend_json["conflicted_prs"], json!([2]));

    let (st_tick, _, body_tick) = http_req(
        addr,
        "POST",
        "/api/v1/merge-queue/tick",
        &[("Content-Type", "application/json")],
        br#"{"target_branch":"main","check_mode":"passed"}"#,
    );
    assert_eq!(
        st_tick,
        200,
        "tick failed: {}",
        String::from_utf8_lossy(&body_tick)
    );
    let tick_json: Value = serde_json::from_slice(&body_tick).unwrap();
    assert_eq!(tick_json["merged_prs"], json!([1, 3]));
    assert_eq!(tick_json["conflicted_prs"], json!([]));

    // Confirm refs/heads/main advanced atomically and contains BOTH a.txt (PR #1) and c.txt (PR #3).
    let final_oid = repo.refs().resolve("refs/heads/main").unwrap();
    assert_ne!(final_oid, base_oid);
    let final_tree = arks_repo::commit_tree_map(&repo, &final_oid).unwrap();
    assert!(
        final_tree.contains_key("a.txt"),
        "PR #1 file missing on main"
    );
    assert!(
        final_tree.contains_key("c.txt"),
        "PR #3 file missing on main"
    );

    // Confirm ForgeStore updated PR #1 & #3 to merged while PR #2 remains open.
    let final_store = ForgeStore::load_shared(repo.common_dir());
    let state_of = |n: u64| {
        final_store
            .pull_requests
            .iter()
            .find(|p| p.number == n)
            .map(|p| p.state.as_str())
    };
    assert_eq!(state_of(1), Some("merged"));
    assert_eq!(state_of(2), Some("open"));
    assert_eq!(state_of(3), Some("merged"));

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}
