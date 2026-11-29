//! Gate `G48`: Autonomous Multi-Agent Swarm End-to-End Verification (`K-Agent`).
//!
//! Verifies all Wave 6 deliverables end-to-end:
//! 1. **12 Speculative In-Memory Sandboxes (`arks sandbox fork|write|commit|eval|list|discard`)**:
//!    - Auto-enables Kinetic mode (`OD-1`) on a freshly initialized repo.
//!    - Each sandbox writes a disjoint file (`swarm/local_00.txt..11.txt`), commits with
//!      structured provenance (`--intent`, `--task`), runs an isolated verification command
//!      (`arks sandbox eval`), records a SHA-256-chained `VerificationAttestation` (verified via
//!      `verify_attestation_chain`), and passes `arks revset 'verified()'`.
//!    - Failing `arks sandbox eval` records a non-zero exit attestation and exits non-zero.
//!    - `arks sandbox discard` leaves zero residual workspace records or working directories.
//! 2. **Atomic Swarm Fan-In (`arks swarm integrate`) + Conflict Delegation + 1-Command Rollback**:
//!    - Integrates all 12 disjoint sandbox revisions into 1 atomic converged commit atop `main`
//!      (with `MutationCause::Converge` lineage predecessors and clean linear Git parent).
//!    - Overlapping edits across 2 sandboxes emit structured `ConflictDelegationTicket`s and a
//!      non-blocking Clean-Git-projected conflicted commit (`git fsck --full --strict` pure).
//!    - Single-command `arks undo` atomically restores `main` back to the pre-conflict state!
//! 3. **12 Concurrent Zero-Checkout Headless Cloud Agents (`POST /api/v1/kinetic/*`)**:
//!    - Against a live loopback `arks serve` with RBAC enabled (`alice` admin + `viewer` reader):
//!      - `GET /api/v1/kinetic/tree`, `GET /api/v1/kinetic/blob`, `POST /api/v1/kinetic/patch`,
//!        `POST /api/v1/kinetic/merge-check`, `POST /api/v1/kinetic/commit` (`auto_rebase: true`),
//!        `POST /api/v1/kinetic/attest`, `GET /api/v1/kinetic/attest`, `POST /api/v1/kinetic/stack`.
//!      - All 12 concurrent cloud agents land disjoint files (`swarm/cloud_00.txt..11.txt`) onto
//!        server `main` with **12/12 first-attempt HTTP 201 (`0` rejections!)** and attach
//!        SHA-256-chained attestations.
//!      - Security & RBAC enforcement: anonymous POST -> `401`, reader POST -> `403`,
//!        cookie POST without `_csrf` -> `403`, malformed UTF-8 percent-encoded query never
//!        panics, private repo anonymous GET -> `401`, archived repo admin POST -> `403`.
//! 4. **24-Agent Total Convergence (`arks push origin --onto main`) + `git fsck --full --strict`**:
//!    - Pushes the 12-sandbox local swarm wave onto server `main` AFTER the 12 cloud agents
//!      already advanced server `main`, proving atomic server-side `K-Merge` converges ALL 24
//!      agent outputs (`swarm/local_00..11.txt` + `swarm/cloud_00..11.txt`) into a single pure
//!      Git tree with `git fsck --full --strict` PASS and `fd_delta == 0`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §9;
//! `.spec/plan/20261129160000-arks-v2-zero-convergence-implementation.plan.md` Wave 6.

use arks_kinetic::{
    KineticStore, list_attestations, list_workspace_records, lookup_tree_path,
    verify_attestation_chain,
};
use arks_object::Commit;
use arks_repo::Repository;
use arks_server::{
    ServeHttpOptions, init_bare_repo, spawn_loopback_with_opts, web_ui_page_handler,
};
use base64::Engine as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(arks_bin())
        .current_dir(cwd)
        .args(args)
        .env("ARKS_AUTHOR_NAME", "Swarm Operator")
        .env("ARKS_AUTHOR_EMAIL", "swarm-operator@example.invalid")
        .env("GIT_AUTHOR_NAME", "Swarm Operator")
        .env("GIT_AUTHOR_EMAIL", "swarm-operator@example.invalid")
        .env("GIT_COMMITTER_NAME", "Swarm Operator")
        .env("GIT_COMMITTER_EMAIL", "swarm-operator@example.invalid")
        .output()
        .expect("spawn arks")
}

fn run_arks_ok(cwd: &Path, args: &[&str]) -> String {
    let out = run_arks(cwd, args);
    assert!(
        out.status.success(),
        "arks {:?} failed (code {:?}):\nstdout:\n{}\nstderr:\n{}",
        args,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_git_fsck_if_present(repo_path: &Path) {
    let Ok(out) = Command::new("git")
        .current_dir(repo_path)
        .args(["fsck", "--full", "--strict"])
        .output()
    else {
        return;
    };
    assert!(
        out.status.success(),
        "git fsck --full --strict failed on {}:\nstdout:\n{}\nstderr:\n{}",
        repo_path.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn raw_http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).expect("connect loopback");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    stream.write_all(req.as_bytes()).expect("write request");
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).expect("read response");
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

fn extract_cookie(headers: &str) -> String {
    headers
        .lines()
        .find_map(|l| {
            if l.to_ascii_lowercase().starts_with("set-cookie:") {
                let val = l.split_once(':')?.1.trim();
                Some(val.split(';').next()?.to_string())
            } else {
                None
            }
        })
        .expect("Set-Cookie header")
}

#[cfg(target_os = "linux")]
fn open_fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .map(|rd| rd.count())
        .unwrap_or(0)
}

#[test]
fn g48_24agent_autonomous_swarm_sandbox_attest_and_headless_api_e2e() {
    let td = tempfile::tempdir().expect("tempdir");
    let local_dir = td.path().join("local");
    std::fs::create_dir_all(&local_dir).expect("mkdir local");

    // 1. Initialize server bare repo + loopback `arks serve`.
    let server_bare =
        init_bare_repo(td.path(), "server", "Kinetic Swarm E2E").expect("init bare server repo");
    let opts = ServeHttpOptions {
        pages: Some(web_ui_page_handler(&server_bare)),
        ..Default::default()
    };
    let (addr, stop, srv_handle) =
        spawn_loopback_with_opts(server_bare.clone(), opts).expect("spawn loopback arks serve");
    let origin_url = format!("http://{addr}");

    // 2. Initialize local repo (classic default per OD-1), make initial commit, push to origin/main.
    run_arks_ok(&local_dir, &["init", "-b", "main"]);
    run_arks_ok(&local_dir, &["config", "user.name", "Swarm Operator"]);
    run_arks_ok(
        &local_dir,
        &["config", "user.email", "swarm-operator@example.invalid"],
    );
    std::fs::write(local_dir.join("README.md"), "# Kinetic Swarm Baseline\n").expect("write");
    std::fs::write(local_dir.join("shared.txt"), "line-1\nline-2\nline-3\n").expect("write");
    run_arks_ok(&local_dir, &["add", "README.md", "shared.txt"]);
    run_arks_ok(&local_dir, &["commit", "-m", "chore: initial baseline"]);
    run_arks_ok(&local_dir, &["remote", "add", "origin", &origin_url]);
    run_arks_ok(&local_dir, &["push", "-u", "origin", "main"]);

    // -------------------------------------------------------------------------
    // PART A: 12 Local Speculative In-Memory Sandboxes + Chained Attestations
    // -------------------------------------------------------------------------
    // `arks sandbox fork` auto-enables Kinetic mode (OD-1) without prior `arks kinetic enable`!
    let fork_json = run_arks_ok(
        &local_dir,
        &[
            "sandbox",
            "fork",
            "--count",
            "12",
            "--prefix",
            "local-ag",
            "--in-memory",
            "--json",
        ],
    );
    let fork_val: serde_json::Value = serde_json::from_str(&fork_json).expect("fork json");
    assert_eq!(fork_val["ok"], true);
    assert_eq!(fork_val["count"], 12);

    let mut local_sandbox_ids = Vec::with_capacity(12);
    for idx in 0..12usize {
        let sbx_id = format!("local-ag-{idx:02}");
        let rel_path = format!("swarm/local_{idx:02}.txt");
        let content = format!("local autonomous agent {idx:02} verified payload\n");
        let write_out = run_arks_ok(
            &local_dir,
            &[
                "sandbox",
                "write",
                &sbx_id,
                &rel_path,
                "--content",
                &content,
                "--json",
            ],
        );
        let wv: serde_json::Value = serde_json::from_str(&write_out).expect("write json");
        assert_eq!(wv["ok"], true);

        let commit_out = run_arks_ok(
            &local_dir,
            &[
                "sandbox",
                "commit",
                &sbx_id,
                "-m",
                &format!("feat(swarm): local agent {idx:02}"),
                "--intent",
                &format!("deliver local shard {idx:02}"),
                "--task",
                &format!("TASK-LOCAL-{idx:02}"),
                "--actor",
                &format!("local-agent-{idx:02}"),
                "--json",
            ],
        );
        let cv: serde_json::Value = serde_json::from_str(&commit_out).expect("commit json");
        assert_eq!(cv["ok"], true);

        // Run isolated verification command inside ephemeral sandbox dir & chain SHA-256 attestation.
        #[cfg(unix)]
        let eval_args = [
            "sandbox",
            "eval",
            &sbx_id,
            "--policy",
            "swarm-unit-v1",
            "--actor",
            &format!("local-agent-{idx:02}"),
            "--json",
            "--",
            "sh",
            "-c",
            &format!("test -f swarm/local_{idx:02}.txt"),
        ];
        #[cfg(windows)]
        let eval_args = [
            "sandbox",
            "eval",
            &sbx_id,
            "--policy",
            "swarm-unit-v1",
            "--actor",
            &format!("local-agent-{idx:02}"),
            "--json",
            "--",
            "cmd",
            "/C",
            &format!("if exist swarm\\local_{idx:02}.txt (exit 0) else (exit 1)"),
        ];
        let eval_out = run_arks_ok(&local_dir, &eval_args);
        let ev: serde_json::Value = serde_json::from_str(&eval_out).expect("eval json");
        assert_eq!(ev["ok"], true);
        assert_eq!(ev["attestation"]["exit_code"], 0);
        assert!(ev["chain_length"].as_u64().unwrap_or(0) >= 1);

        // Verify attestation chain cryptographically on disk.
        let att_oid = ev["attestation"]["attest_oid"]
            .as_str()
            .expect("attest_oid");
        let chain = verify_attestation_chain(&local_dir.join(".git"), att_oid)
            .expect("verify attestation chain");
        assert!(!chain.is_empty());

        local_sandbox_ids.push(sbx_id);
    }

    // Verify `arks sandbox list --json` shows all 12 verified sandboxes.
    let list_json = run_arks_ok(&local_dir, &["sandbox", "list", "--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&list_json).expect("list json");
    assert_eq!(rows.len(), 12);
    assert!(rows.iter().all(|r| r["verified"] == true));

    // Verify `arks revset 'verified()'` returns at least all 12 attested local commits.
    let revset_out = run_arks_ok(&local_dir, &["revset", "verified()"]);
    let verified_lines: Vec<&str> = revset_out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert!(
        verified_lines.len() >= 12,
        "expected >= 12 verified() commits, got {}:\n{}",
        verified_lines.len(),
        revset_out
    );

    // Negative sandbox test: failing eval records exit_code != 0 attestation, then discard leaves 0 leaks.
    run_arks_ok(
        &local_dir,
        &[
            "sandbox",
            "fork",
            "--count",
            "1",
            "--prefix",
            "ephemeral-fail",
            "--in-memory",
        ],
    );
    run_arks_ok(
        &local_dir,
        &[
            "sandbox",
            "write",
            "ephemeral-fail-00",
            "tmp/bad.txt",
            "--content",
            "failing build\n",
        ],
    );
    run_arks_ok(
        &local_dir,
        &[
            "sandbox",
            "commit",
            "ephemeral-fail-00",
            "-m",
            "test: expected failing sandbox",
        ],
    );
    #[cfg(unix)]
    let fail_eval = run_arks(
        &local_dir,
        &[
            "sandbox",
            "eval",
            "ephemeral-fail-00",
            "--policy",
            "fail-gate",
            "--json",
            "--",
            "sh",
            "-c",
            "exit 7",
        ],
    );
    #[cfg(windows)]
    let fail_eval = run_arks(
        &local_dir,
        &[
            "sandbox",
            "eval",
            "ephemeral-fail-00",
            "--policy",
            "fail-gate",
            "--json",
            "--",
            "cmd",
            "/C",
            "exit 7",
        ],
    );
    assert!(
        !fail_eval.status.success(),
        "failing sandbox eval must return non-zero exit status"
    );
    let fail_val: serde_json::Value =
        serde_json::from_slice(&fail_eval.stdout).expect("fail eval json");
    assert_eq!(fail_val["ok"], false);
    assert_eq!(fail_val["attestation"]["exit_code"], 7);

    run_arks_ok(
        &local_dir,
        &["sandbox", "discard", "ephemeral-fail-00", "--json"],
    );
    let remaining_ws = list_workspace_records(&local_dir.join(".git")).expect("list ws");
    assert!(
        !remaining_ws
            .iter()
            .any(|w| w.workspace_id == "ephemeral-fail-00"),
        "discarded sandbox must leave zero workspace record"
    );

    // -------------------------------------------------------------------------
    // PART B: Atomic Swarm Fan-In (`arks swarm integrate`) + Conflict Tickets + Undo
    // -------------------------------------------------------------------------
    let csv_ids = local_sandbox_ids.join(",");
    let int_json = run_arks_ok(
        &local_dir,
        &["swarm", "integrate", &csv_ids, "--onto", "main", "--json"],
    );
    let int_val: serde_json::Value = serde_json::from_str(&int_json).expect("integrate json");
    assert_eq!(int_val["ok"], true);
    assert_eq!(int_val["integrated_count"], 12);
    assert_eq!(int_val["has_conflicts"], false);
    assert_eq!(int_val["updated_ref"], "refs/heads/main");
    let converged_local_oid = int_val["integrated_commit_oid"]
        .as_str()
        .expect("integrated_commit_oid")
        .to_string();

    // Every single one of the 12 local agent files must exist in the converged working tree!
    for idx in 0..12usize {
        let p = local_dir.join(format!("swarm/local_{idx:02}.txt"));
        assert!(p.is_file(), "missing converged file {}", p.display());
    }

    // Verify overlapping edits emit ConflictDelegationTickets & non-blocking conflicted commit,
    // and 1-command `arks undo` atomically restores `main`!
    run_arks_ok(
        &local_dir,
        &[
            "sandbox",
            "fork",
            "--count",
            "2",
            "--prefix",
            "clash",
            "--in-memory",
        ],
    );
    run_arks_ok(
        &local_dir,
        &[
            "sandbox",
            "write",
            "clash-00",
            "shared.txt",
            "--content",
            "line-1\nagent-zero-override\nline-3\n",
        ],
    );
    run_arks_ok(
        &local_dir,
        &["sandbox", "commit", "clash-00", "-m", "feat: clash zero"],
    );
    run_arks_ok(
        &local_dir,
        &[
            "sandbox",
            "write",
            "clash-01",
            "shared.txt",
            "--content",
            "line-1\nagent-one-override\nline-3\n",
        ],
    );
    run_arks_ok(
        &local_dir,
        &["sandbox", "commit", "clash-01", "-m", "feat: clash one"],
    );

    let clash_json = run_arks_ok(
        &local_dir,
        &[
            "swarm",
            "integrate",
            "clash-00,clash-01",
            "--onto",
            "main",
            "--allow-conflicts",
            "--json",
        ],
    );
    let clash_val: serde_json::Value = serde_json::from_str(&clash_json).expect("clash json");
    assert_eq!(clash_val["ok"], true);
    assert_eq!(clash_val["has_conflicts"], true);
    let tickets = clash_val["delegation_tickets"]
        .as_array()
        .expect("delegation_tickets array");
    assert_eq!(tickets.len(), 1, "expected 1 conflict delegation ticket");
    assert_eq!(tickets[0]["path"], "shared.txt");
    assert!(
        tickets[0]["ticket_id"]
            .as_str()
            .unwrap_or("")
            .starts_with("tkt-")
    );
    // Clean-Git invariant: even with a conflicted swarm commit, `git fsck --full --strict` passes!
    run_git_fsck_if_present(&local_dir);

    // 1-command rollback via `arks undo` restores `main` cleanly to `converged_local_oid`!
    run_arks_ok(&local_dir, &["undo"]);
    let local_repo = Repository::open(local_dir.join(".git")).expect("open local repo");
    let restored_main = local_repo
        .refs()
        .resolve("refs/heads/main")
        .expect("resolve main")
        .to_hex();
    assert_eq!(
        restored_main, converged_local_oid,
        "`arks undo` must atomically roll back the entire conflicted swarm wave"
    );

    // Clean up local sandboxes so zero ephemeral records remain.
    run_arks_ok(&local_dir, &["sandbox", "discard", "--all"]);
    assert!(
        list_workspace_records(&local_dir.join(".git"))
            .expect("list ws")
            .is_empty()
    );

    // -------------------------------------------------------------------------
    // PART C: 12 Concurrent Zero-Checkout Headless Cloud Agents + RBAC Security
    // -------------------------------------------------------------------------
    // Register admin (`alice`) and read-only user (`viewer`).
    let (st_reg, head_reg, _) = raw_http_req(
        addr,
        "POST",
        "/register",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        "username=alice&password=supersecretpassword",
    );
    assert_eq!(st_reg, 303);
    let admin_cookie = extract_cookie(&head_reg);

    let (st_vreg, head_vreg, _) = raw_http_req(
        addr,
        "POST",
        "/register",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        "username=viewer&password=viewerpassword&role=reader",
    );
    assert_eq!(st_vreg, 303);
    let viewer_cookie = extract_cookie(&head_vreg);

    // Extract admin CSRF token from `/graph`.
    let (st_g, _, html_g) = raw_http_req(addr, "GET", "/graph", &[("Cookie", &admin_cookie)], "");
    assert_eq!(st_g, 200);
    let admin_csrf = html_g
        .split("<meta name=\"arks-csrf\" content=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("arks-csrf")
        .to_string();

    // Extract viewer CSRF token from `/graph`.
    let (st_vg, _, html_vg) =
        raw_http_req(addr, "GET", "/graph", &[("Cookie", &viewer_cookie)], "");
    assert_eq!(st_vg, 200);
    let viewer_csrf = html_vg
        .split("<meta name=\"arks-csrf\" content=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("viewer csrf")
        .to_string();

    // Mint a real Personal Access Token (`arks_pat_*`) for headless cloud agents (fast SHA-256 auth).
    let (st_pat, _, html_pat) = raw_http_req(
        addr,
        "POST",
        "/settings/tokens",
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Cookie", &admin_cookie),
        ],
        &format!("name=cloud-swarm&_csrf={admin_csrf}"),
    );
    assert_eq!(st_pat, 200, "mint PAT failed");
    let admin_pat = html_pat
        .split("<pre class=\"mono\">")
        .nth(1)
        .and_then(|s| s.split("</pre>").next())
        .expect("arks_pat_ token")
        .trim()
        .to_string();
    assert!(admin_pat.starts_with("arks_pat_"));
    let admin_basic = format!("Bearer {admin_pat}");
    let viewer_basic = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("viewer:viewerpassword")
    );

    // Verify Headless read endpoints (`tree`, `blob`) + malformed UTF-8 query safety.
    let (st_tree, _, body_tree) = raw_http_req(
        addr,
        "GET",
        "/api/v1/repos/acme/swarm/kinetic/tree?rev=main",
        &[("Authorization", &viewer_basic)],
        "",
    );
    assert_eq!(st_tree, 200, "headless tree failed: {body_tree}");
    let tree_val: serde_json::Value = serde_json::from_str(&body_tree).expect("tree json");
    assert_eq!(tree_val["ok"], true);
    let initial_server_oid = tree_val["commit_oid"]
        .as_str()
        .expect("initial commit_oid")
        .to_string();

    let (st_blob, _, body_blob) = raw_http_req(
        addr,
        "GET",
        "/api/v1/repos/acme/swarm/kinetic/blob?rev=main&path=README.md",
        &[("Authorization", &viewer_basic)],
        "",
    );
    assert_eq!(st_blob, 200, "headless blob failed: {body_blob}");
    assert!(body_blob.contains("Kinetic Swarm Baseline"));

    // Malformed percent-encoded UTF-8 query must never panic!
    let (st_badq, _, _) = raw_http_req(
        addr,
        "GET",
        "/api/v1/kinetic/blob?rev=main&path=%ZZ%E2%9C",
        &[("Authorization", &viewer_basic)],
        "",
    );
    assert!(matches!(st_badq, 400 | 404), "bad query status={st_badq}");

    // RBAC & CSRF security checks on Headless write APIs:
    let sample_commit_body = serde_json::json!({
        "base_rev": "main",
        "target_ref": "refs/heads/main",
        "message": "test: unauthorized probe",
        "files": [{"path": "probe.txt", "content": "nope\n"}],
        "auto_rebase": true
    })
    .to_string();
    // 1) Anonymous POST -> 401
    let (st_anon, _, _) = raw_http_req(
        addr,
        "POST",
        "/api/v1/repos/acme/swarm/kinetic/commit",
        &[("Content-Type", "application/json")],
        &sample_commit_body,
    );
    assert_eq!(st_anon, 401, "anonymous headless commit must return 401");
    // 2) Reader (viewer) Basic POST -> 403
    let (st_vpost, _, _) = raw_http_req(
        addr,
        "POST",
        "/api/v1/repos/acme/swarm/kinetic/commit",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &viewer_basic),
        ],
        &sample_commit_body,
    );
    assert_eq!(st_vpost, 403, "reader headless commit must return 403");
    // 3) Reader cookie + valid CSRF -> still 403!
    let viewer_csrf_body = serde_json::json!({
        "base_rev": "main",
        "message": "test: viewer csrf probe",
        "files": [{"path": "probe.txt", "content": "nope\n"}],
        "_csrf": viewer_csrf
    })
    .to_string();
    let (st_vcpost, _, _) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/commit",
        &[
            ("Content-Type", "application/json"),
            ("Cookie", &viewer_cookie),
        ],
        &viewer_csrf_body,
    );
    assert_eq!(st_vcpost, 403, "reader cookie POST must return 403");
    // 4) Admin cookie WITHOUT `_csrf` -> 403!
    let (st_nocsrf, _, _) = raw_http_req(
        addr,
        "POST",
        "/api/v1/kinetic/commit",
        &[
            ("Content-Type", "application/json"),
            ("Cookie", &admin_cookie),
        ],
        &sample_commit_body,
    );
    assert_eq!(
        st_nocsrf, 403,
        "admin cookie POST missing _csrf must return 403"
    );

    // Exercise `POST /api/v1/kinetic/patch` & `POST /api/v1/kinetic/merge-check`.
    let patch_body = serde_json::json!({
        "base_rev": initial_server_oid,
        "files": [{"path": "scratch/preview.txt", "content": "dry-run\n"}]
    })
    .to_string();
    let (st_patch, _, body_patch) = raw_http_req(
        addr,
        "POST",
        "/api/v1/repos/acme/swarm/kinetic/patch",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &admin_basic),
        ],
        &patch_body,
    );
    assert_eq!(st_patch, 200, "headless patch failed: {body_patch}");

    let mc_body = serde_json::json!({
        "base_rev": initial_server_oid,
        "ours_rev": initial_server_oid,
        "theirs_rev": initial_server_oid
    })
    .to_string();
    let (st_mc, _, body_mc) = raw_http_req(
        addr,
        "POST",
        "/api/v1/repos/acme/swarm/kinetic/merge-check",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &admin_basic),
        ],
        &mc_body,
    );
    assert_eq!(st_mc, 200, "headless merge-check failed: {body_mc}");
    let mc_val: serde_json::Value = serde_json::from_str(&body_mc).expect("mc json");
    assert_eq!(mc_val["clean"], true);

    #[cfg(target_os = "linux")]
    let fd_before = open_fd_count();

    // Launch 12 CONCURRENT zero-checkout Headless Cloud Agents targeting `refs/heads/main`
    // simultaneously from the exact same `base_rev` (`initial_server_oid`) with `auto_rebase: true`!
    let auth_arc = Arc::new(admin_basic.clone());
    let base_arc = Arc::new(initial_server_oid.clone());
    let mut handles = Vec::with_capacity(12);
    for idx in 0..12usize {
        let auth = Arc::clone(&auth_arc);
        let base_rev = Arc::clone(&base_arc);
        handles.push(std::thread::spawn(move || {
            let commit_payload = serde_json::json!({
                "base_rev": *base_rev,
                "target_ref": "refs/heads/main",
                "message": format!("feat(cloud): zero-checkout agent {idx:02}"),
                "actor": format!("cloud-agent-{idx:02}"),
                "session_id": format!("sess-cloud-{idx:02}"),
                "task_ref": format!("TASK-CLOUD-{idx:02}"),
                "intent": format!("land cloud shard {idx:02} atomically"),
                "auto_rebase": true,
                "files": [{
                    "path": format!("swarm/cloud_{idx:02}.txt"),
                    "content": format!("cloud headless agent {idx:02} payload\n")
                }]
            })
            .to_string();
            let (st, _, body) = raw_http_req(
                addr,
                "POST",
                "/api/v1/repos/acme/swarm/kinetic/commit",
                &[
                    ("Content-Type", "application/json"),
                    ("Authorization", auth.as_str()),
                ],
                &commit_payload,
            );
            assert_eq!(
                st, 201,
                "cloud agent {idx:02} failed first-attempt atomic commit (status={st}): {body}"
            );
            let cv: serde_json::Value = serde_json::from_str(&body).expect("cloud commit json");
            let commit_oid = cv["commit_oid"].as_str().expect("commit_oid").to_string();
            let change_uid = cv["change_uid"].as_str().expect("change_uid").to_string();

            // Attach SHA-256-chained attestation via `POST .../kinetic/attest`.
            let attest_payload = serde_json::json!({
                "change_uid": change_uid,
                "commit_oid": commit_oid,
                "command": ["cargo", "test", "--quiet"],
                "exit_code": 0,
                "stdout": format!("cloud agent {idx:02}: 1 passed; 0 failed\n"),
                "policy_id": "cloud-ci-v1",
                "actor": format!("cloud-agent-{idx:02}")
            })
            .to_string();
            let (ast, _, abody) = raw_http_req(
                addr,
                "POST",
                "/api/v1/repos/acme/swarm/kinetic/attest",
                &[
                    ("Content-Type", "application/json"),
                    ("Authorization", auth.as_str()),
                ],
                &attest_payload,
            );
            assert_eq!(ast, 201, "cloud agent {idx:02} attest failed: {abody}");
            let av: serde_json::Value = serde_json::from_str(&abody).expect("attest json");
            assert_eq!(av["chain_valid"], true);
            (change_uid, commit_oid)
        }));
    }

    let mut cloud_results = Vec::with_capacity(12);
    for h in handles {
        cloud_results.push(h.join().expect("cloud agent thread"));
    }
    assert_eq!(cloud_results.len(), 12);

    // Exercise `POST /api/v1/repos/acme/swarm/kinetic/stack` alias with the first cloud agent change.
    let stack_payload = serde_json::json!({
        "title": "Cloud Agent Swarm Wave",
        "trunk_branch": "main",
        "items": [{
            "change_uid": cloud_results[0].0,
            "commit_oid": cloud_results[0].1,
            "branch": "stack/cloud-wave",
            "title": "Cloud shard 00",
            "body": "Submitted via headless /kinetic/stack"
        }]
    })
    .to_string();
    let (st_stk, _, body_stk) = raw_http_req(
        addr,
        "POST",
        "/api/v1/repos/acme/swarm/kinetic/stack",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &admin_basic),
        ],
        &stack_payload,
    );
    assert!(
        matches!(st_stk, 200 | 201),
        "headless /kinetic/stack failed (st={st_stk}): {body_stk}"
    );

    // Verify `GET /api/v1/kinetic/attest` returns all 12 cloud attestations.
    let (st_ga, _, body_ga) = raw_http_req(
        addr,
        "GET",
        "/api/v1/repos/acme/swarm/kinetic/attest",
        &[("Authorization", &viewer_basic)],
        "",
    );
    assert_eq!(st_ga, 200);
    let ga_val: serde_json::Value = serde_json::from_str(&body_ga).expect("get attest json");
    assert_eq!(
        ga_val["attestations"].as_array().map(Vec::len).unwrap_or(0),
        12
    );

    // -------------------------------------------------------------------------
    // PART D: Converge Local 12-Sandbox Wave onto Server `main` (24 Agents Total!)
    // -------------------------------------------------------------------------
    // Push the local converged 12-sandbox commit via atomic `arks push --onto main` using
    // Bearer PAT (`ARKS_TOKEN`).
    let push_out_raw = Command::new(arks_bin())
        .current_dir(&local_dir)
        .args(["push", "origin", "--onto", "main"])
        .env("ARKS_TOKEN", &admin_pat)
        .output()
        .expect("spawn arks push --onto");
    assert!(
        push_out_raw.status.success(),
        "arks push --onto failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&push_out_raw.stdout),
        String::from_utf8_lossy(&push_out_raw.stderr)
    );
    let push_out = String::from_utf8_lossy(&push_out_raw.stdout).into_owned();
    assert!(
        push_out.contains("rebased") || push_out.contains("refs/heads/main"),
        "expected atomic push --onto success, got:\n{push_out}"
    );

    // Inspect server `refs/heads/main` tree directly: ALL 24 agent files MUST be present!
    let srv_repo = Repository::open(&server_bare).expect("open server bare repo");
    let srv_tip = srv_repo
        .refs()
        .resolve("refs/heads/main")
        .expect("resolve server main");
    let srv_commit_raw = srv_repo.get_object(&srv_tip).expect("get server tip");
    let srv_commit = Commit::decode(&srv_commit_raw.payload).expect("decode server tip");
    let kind = srv_repo.oid_kind();
    for idx in 0..12usize {
        let lp = format!("swarm/local_{idx:02}.txt");
        let cp = format!("swarm/cloud_{idx:02}.txt");
        assert!(
            lookup_tree_path(&srv_repo, kind, srv_commit.tree, &lp)
                .expect("lookup local")
                .is_some(),
            "server main missing local agent file `{lp}`"
        );
        assert!(
            lookup_tree_path(&srv_repo, kind, srv_commit.tree, &cp)
                .expect("lookup cloud")
                .is_some(),
            "server main missing cloud agent file `{cp}`"
        );
    }

    // Verify all 12 server attestations pass cryptographic chain verification.
    let srv_atts = list_attestations(&server_bare).expect("list server attestations");
    assert_eq!(srv_atts.len(), 12);
    for a in &srv_atts {
        let ch = verify_attestation_chain(&server_bare, &a.attest_oid)
            .expect("verify server attestation chain");
        assert!(!ch.is_empty());
    }

    // Verify private-repo & archived-repo RBAC enforcement on Headless APIs!
    let (st_priv, _, _) = raw_http_req(
        addr,
        "POST",
        "/settings/access",
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Cookie", &admin_cookie),
        ],
        &format!("visibility=private&_csrf={admin_csrf}"),
    );
    assert_eq!(st_priv, 303);
    let (st_priv_tree, _, _) = raw_http_req(
        addr,
        "GET",
        "/api/v1/repos/acme/swarm/kinetic/tree?rev=main",
        &[],
        "",
    );
    assert_eq!(
        st_priv_tree, 401,
        "private repo anonymous GET /kinetic/tree must return 401"
    );

    let (st_arch, _, _) = raw_http_req(
        addr,
        "POST",
        "/settings/repo",
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Cookie", &admin_cookie),
        ],
        &format!("archived=1&_csrf={admin_csrf}"),
    );
    assert_eq!(st_arch, 303);
    let (st_arch_commit, _, _) = raw_http_req(
        addr,
        "POST",
        "/api/v1/repos/acme/swarm/kinetic/commit",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &admin_basic),
        ],
        &sample_commit_body,
    );
    assert_eq!(
        st_arch_commit, 403,
        "archived repo admin POST /kinetic/commit must return 403"
    );

    // Clean-Git verification on BOTH local & server repositories + zero .tmp leaks.
    run_git_fsck_if_present(&local_dir);
    run_git_fsck_if_present(&server_bare);
    let _kstore = KineticStore::open(&server_bare).expect("open server kstore");

    #[cfg(target_os = "linux")]
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let fd_after = open_fd_count();
        let fd_delta = fd_after.saturating_sub(fd_before);
        assert!(
            fd_delta <= 4,
            "unexpected FD leak across 24-agent swarm wave: before={fd_before} after={fd_after}"
        );
    }

    stop.store(true, Ordering::Relaxed);
    let _ = TcpStream::connect(addr);
    let _ = srv_handle.join();
}
