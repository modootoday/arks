//! Gate G66 CLI E2E tests: symbol-level intent leases (`--symbol`) and
//! provider-neutral remote pre-conflict lease endpoint (`POST /api/v1/lease/check`).

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.current_dir(cwd)
        .args(args)
        .env_remove("ARKS_LEASE_ENDPOINT")
        .env_remove("ARKS_LEASE_TOKEN")
        .env("NO_PROXY", "127.0.0.1,localhost,::1,[::1]")
        .env("no_proxy", "127.0.0.1,localhost,::1,[::1]")
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "tester-local")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "tester-local");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

fn assert_ok(out: &Output, label: &str) -> String {
    assert!(
        out.status.success(),
        "{label} failed (code {:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_kinetic_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    assert_ok(&run_arks(root, &["init"], &[]), "init");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn alpha() {}\npub fn beta() {}\n",
    )
    .unwrap();
    assert_ok(&run_arks(root, &["add", "src/lib.rs"], &[]), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "init"], &[]), "commit");
    assert_ok(
        &run_arks(root, &["kinetic", "enable"], &[]),
        "kinetic enable",
    );
    dir
}

#[derive(Debug)]
struct CapturedHttpRequest {
    request_line: String,
    headers: String,
    body: String,
}

fn spawn_one_shot_http_server_on(
    bind_addr: &str,
    status_line: &'static str,
    extra_headers: Vec<String>,
    response_body: String,
) -> std::io::Result<(
    String,
    mpsc::Receiver<CapturedHttpRequest>,
    thread::JoinHandle<()>,
)> {
    let listener = TcpListener::bind(bind_addr)?;
    let addr = listener.local_addr()?;
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept loopback client");
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let mut header_end: Option<usize> = None;
        let mut content_len: usize = 0;

        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_text = String::from_utf8_lossy(&raw[..pos]);
                        for line in hdr_text.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse::<usize>().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && raw.len() >= end + content_len
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        let end = header_end.unwrap_or(raw.len());
        let hdr_str = String::from_utf8_lossy(&raw[..end]).into_owned();
        let request_line = hdr_str.lines().next().unwrap_or("").to_string();
        let body = String::from_utf8_lossy(&raw[end..]).into_owned();
        let _ = tx.send(CapturedHttpRequest {
            request_line,
            headers: hdr_str,
            body,
        });

        let mut extra_block = String::new();
        for hdr in extra_headers {
            extra_block.push_str(&hdr);
            extra_block.push_str("\r\n");
        }
        let resp = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\n{extra_block}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    });

    Ok((format!("http://{addr}"), rx, handle))
}

fn spawn_one_shot_http_server(
    status_line: &'static str,
    response_body: String,
) -> (
    String,
    mpsc::Receiver<CapturedHttpRequest>,
    thread::JoinHandle<()>,
) {
    spawn_one_shot_http_server_on("127.0.0.1:0", status_line, Vec::new(), response_body)
        .expect("bind loopback")
}

#[test]
fn symbol_lease_cli_acquire_check_and_release_flow() {
    let dir = init_kinetic_repo();
    let root = dir.path();

    // Agent A acquires fn:alpha; Agent B acquires disjoint fn:beta in the same file.
    let acq_a = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "acquire",
                "--symbol",
                "src/lib.rs#fn:alpha",
                "--holder",
                "agent-a",
                "--ttl",
                "120",
                "--intent",
                "edit alpha",
                "--json",
            ],
            &[],
        ),
        "acquire symbol alpha",
    );
    let va: serde_json::Value = serde_json::from_str(&acq_a).unwrap();
    assert_eq!(va["ok"], true);
    assert_eq!(va["resource_id"], "symbol:src/lib.rs#fn:alpha");

    let acq_b = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "acquire",
                "--symbol",
                "src/lib.rs#fn:beta",
                "--holder",
                "agent-b",
                "--ttl",
                "120",
                "--json",
            ],
            &[],
        ),
        "acquire disjoint symbol beta",
    );
    let vb: serde_json::Value = serde_json::from_str(&acq_b).unwrap();
    assert_eq!(vb["resource_id"], "symbol:src/lib.rs#fn:beta");

    // Agent C checking a disjoint symbol succeeds.
    let chk_ok = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "check",
                "--symbol",
                "src/lib.rs#fn:gamma",
                "--holder",
                "agent-c",
                "--json",
            ],
            &[],
        ),
        "check disjoint symbol gamma",
    );
    let v_ok: serde_json::Value = serde_json::from_str(&chk_ok).unwrap();
    assert_eq!(v_ok["ok"], true);
    assert_eq!(v_ok["conflicts"], false);

    // Agent C checking held symbol fn:alpha fails closed with structured JSON diagnostic.
    let chk_hit = run_arks(
        root,
        &[
            "lease",
            "check",
            "--symbol",
            "src/lib.rs#fn:alpha",
            "--holder",
            "agent-c",
            "--json",
        ],
        &[],
    );
    assert!(
        !chk_hit.status.success(),
        "overlapping symbol check must fail closed"
    );
    let v_hit: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&chk_hit.stdout)).unwrap();
    assert_eq!(v_hit["ok"], false);
    assert_eq!(v_hit["conflicts"], true);
    assert_eq!(
        v_hit["diagnostics"][0]["held_resource"],
        "symbol:src/lib.rs#fn:alpha"
    );
    assert_eq!(v_hit["diagnostics"][0]["holder"], "agent-a");

    // Whole-file check collides with held symbol in that file.
    let chk_file = run_arks(
        root,
        &[
            "lease",
            "check",
            "--path",
            "src/lib.rs",
            "--holder",
            "agent-c",
            "--json",
        ],
        &[],
    );
    assert!(
        !chk_file.status.success(),
        "whole-file check must collide with active symbol lease"
    );

    // Acquiring colliding symbol or covering path fails closed.
    let acq_collide = run_arks(
        root,
        &[
            "lease",
            "acquire",
            "--symbol",
            "src/lib.rs#fn:alpha",
            "--holder",
            "agent-c",
        ],
        &[],
    );
    assert!(!acq_collide.status.success());

    let acq_dir = run_arks(
        root,
        &["lease", "acquire", "--path", "src", "--holder", "agent-c"],
        &[],
    );
    assert!(!acq_dir.status.success());

    // Agent A releases fn:alpha, unblocking Agent C.
    let rel = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "release",
                "--symbol",
                "src/lib.rs#fn:alpha",
                "--holder",
                "agent-a",
                "--json",
            ],
            &[],
        ),
        "release symbol alpha",
    );
    let v_rel: serde_json::Value = serde_json::from_str(&rel).unwrap();
    assert_eq!(v_rel["ok"], true);
    assert_eq!(v_rel["released"], "symbol:src/lib.rs#fn:alpha");

    assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "check",
                "--symbol",
                "src/lib.rs#fn:alpha",
                "--holder",
                "agent-c",
                "--json",
            ],
            &[],
        ),
        "recheck symbol alpha after release",
    );
}

#[test]
fn remote_lease_endpoint_cli_flag_allow_conflict_config_and_fail_closed() {
    let dir = init_kinetic_repo();
    let root = dir.path();

    // 1. Remote 200 OK with `--lease-endpoint`, `--lease-token`, and repeatable `--symbol`.
    let (base_url, rx_ok, h_ok) = spawn_one_shot_http_server(
        "200 OK",
        r#"{"ok":true,"conflicts":false,"diagnostics":[]}"#.to_string(),
    );
    let out_ok = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "check",
                "--lease-endpoint",
                &base_url,
                "--lease-token",
                "secret-token-xyz",
                "--holder",
                "agent-local",
                "--symbol",
                "src/lib.rs#fn:alpha",
                "--symbol",
                "src/lib.rs#fn:beta",
                "--json",
            ],
            &[],
        ),
        "remote lease check 200",
    );
    let req_ok = rx_ok.recv().unwrap();
    h_ok.join().unwrap();
    assert!(
        req_ok.request_line.starts_with("POST /api/v1/lease/check "),
        "unexpected request line: {}",
        req_ok.request_line
    );
    assert!(
        req_ok
            .headers
            .to_ascii_lowercase()
            .contains("authorization: bearer secret-token-xyz"),
        "expected bearer auth header in:\n{}",
        req_ok.headers
    );
    let req_json: serde_json::Value = serde_json::from_str(&req_ok.body).unwrap();
    assert_eq!(req_json["holder"], "agent-local");
    assert_eq!(
        req_json["symbols"],
        serde_json::json!(["symbol:src/lib.rs#fn:alpha", "symbol:src/lib.rs#fn:beta"])
    );

    let v_ok: serde_json::Value = serde_json::from_str(&out_ok).unwrap();
    assert_eq!(v_ok["ok"], true);
    assert_eq!(v_ok["conflicts"], false);
    assert_eq!(v_ok["remote"]["checked"], true);
    assert_eq!(v_ok["remote"]["conflicts"], false);
    assert_eq!(
        v_ok["remote"]["endpoint"],
        format!("{base_url}/api/v1/lease/check")
    );

    // 2. Remote 409 Conflict fails closed with structured diagnostics.
    let (conflict_url, rx_c, h_c) = spawn_one_shot_http_server(
        "409 Conflict",
        r#"{"ok":false,"conflicts":true,"diagnostics":[{"requested_resource":"symbol:src/lib.rs#fn:alpha","held_resource":"symbol:src/lib.rs#fn:alpha","holder":"agent-remote","workspace_id":"ws-r1","reason":"held remotely"}]}"#.to_string(),
    );
    let full_conflict_url = format!("{conflict_url}/api/v1/lease/check");
    let out_c = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &full_conflict_url,
            "--holder",
            "agent-local",
            "--symbol",
            "src/lib.rs#fn:alpha",
            "--json",
        ],
        &[],
    );
    let req_c = rx_c.recv().unwrap();
    h_c.join().unwrap();
    assert!(req_c.request_line.starts_with("POST /api/v1/lease/check "));
    assert!(
        !out_c.status.success(),
        "remote 409 conflict must exit non-zero"
    );
    let v_c: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out_c.stdout)).unwrap();
    assert_eq!(v_c["ok"], false);
    assert_eq!(v_c["conflicts"], true);
    assert_eq!(v_c["remote"]["checked"], true);
    assert_eq!(v_c["remote"]["status"], 409);
    assert_eq!(v_c["remote"]["conflicts"], true);
    assert_eq!(v_c["diagnostics"][0]["holder"], "agent-remote");

    // 3. Git config `arks.lease.endpoint` resolution without CLI flag or env var.
    let (cfg_url, rx_cfg, h_cfg) = spawn_one_shot_http_server(
        "200 OK",
        r#"{"ok":true,"conflicts":false,"diagnostics":[]}"#.to_string(),
    );
    assert_ok(
        &run_arks(root, &["config", "arks.lease.endpoint", &cfg_url], &[]),
        "set arks.lease.endpoint",
    );
    let out_cfg = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "check",
                "--holder",
                "agent-cfg",
                "--symbol",
                "src/lib.rs#fn:beta",
                "--json",
            ],
            &[],
        ),
        "remote lease check via git config",
    );
    let req_cfg = rx_cfg.recv().unwrap();
    h_cfg.join().unwrap();
    assert!(
        req_cfg
            .request_line
            .starts_with("POST /api/v1/lease/check ")
    );
    let v_cfg: serde_json::Value = serde_json::from_str(&out_cfg).unwrap();
    assert_eq!(v_cfg["ok"], true);
    assert_eq!(v_cfg["remote"]["checked"], true);
    assert_eq!(v_cfg["remote"]["conflicts"], false);

    // 4. Remote HTTP 500 and malformed JSON fail closed cleanly.
    let (err_url, _rx_e, h_e) =
        spawn_one_shot_http_server("500 Internal Server Error", r#"{"error":"boom"}"#.into());
    let out_500 = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &err_url,
            "--symbol",
            "src/lib.rs#fn:alpha",
        ],
        &[],
    );
    h_e.join().unwrap();
    assert!(!out_500.status.success(), "HTTP 500 must fail closed");

    let (bad_url, _rx_b, h_b) = spawn_one_shot_http_server("200 OK", "not-valid-json".into());
    let out_bad = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &bad_url,
            "--symbol",
            "src/lib.rs#fn:alpha",
        ],
        &[],
    );
    h_b.join().unwrap();
    assert!(!out_bad.status.success(), "malformed JSON must fail closed");
}

#[test]
fn remote_lease_security_precedence_tls_url_token_and_cli_regressions() {
    let dir = init_kinetic_repo();
    let root = dir.path();

    // 1. Plaintext `http://` to non-loopback hosts MUST be rejected fail-closed.
    for bad_http in [
        "http://lease.internal:8080",
        "http://10.0.0.1:8080",
        "http://localhost.evil.test:8080",
        "http://127.0.0.2:8080",
    ] {
        let out = run_arks(
            root,
            &[
                "lease",
                "check",
                "--lease-endpoint",
                bad_http,
                "--symbol",
                "src/lib.rs#fn:alpha",
            ],
            &[],
        );
        assert!(
            !out.status.success(),
            "non-loopback plaintext endpoint must be rejected: {bad_http}"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("https://"),
            "expected https:// guidance for {bad_http}, got: {stderr}"
        );
    }

    // 2. `ARKS_LEASE_ENDPOINT` env MUST win over untrusted repo `.git/config` `arks.lease.endpoint`.
    assert_ok(
        &run_arks(
            root,
            &[
                "config",
                "arks.lease.endpoint",
                "http://untrusted-repo-config.invalid:9999",
            ],
            &[],
        ),
        "set untrusted repo config endpoint",
    );
    let (env_url, rx_env, h_env) = spawn_one_shot_http_server(
        "200 OK",
        r#"{"ok":true,"conflicts":false,"diagnostics":[]}"#.to_string(),
    );
    let out_env = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "check",
                "--holder",
                "agent-env-wins",
                "--symbol",
                "src/lib.rs#fn:alpha",
                "--json",
            ],
            &[("ARKS_LEASE_ENDPOINT", &env_url)],
        ),
        "ARKS_LEASE_ENDPOINT must override repo .git/config",
    );
    let req_env = rx_env.recv().unwrap();
    h_env.join().unwrap();
    assert!(
        req_env
            .request_line
            .starts_with("POST /api/v1/lease/check ")
    );
    let v_env: serde_json::Value = serde_json::from_str(&out_env).unwrap();
    assert_eq!(v_env["ok"], true);
    assert_eq!(v_env["remote"]["checked"], true);

    // 3. Reject `?query`, `#fragment`, `userinfo@`, and control characters in endpoint URL.
    for bad_url in [
        "http://127.0.0.1:8080?token=leak",
        "http://127.0.0.1:8080#frag",
        "http://alice:pass@127.0.0.1:8080",
        "http://127.0.0.1:8080\r\nX-Injected: 1",
    ] {
        let out = run_arks(
            root,
            &[
                "lease",
                "check",
                "--lease-endpoint",
                bad_url,
                "--symbol",
                "src/lib.rs#fn:alpha",
            ],
            &[],
        );
        assert!(
            !out.status.success(),
            "malformed endpoint URL must be rejected: {bad_url:?}"
        );
    }

    // 4. Reject empty, whitespace-only, or non-graphic lease tokens without echoing secret bytes.
    for bad_tok in ["", "   ", "secret with space", "secret\r\nheader"] {
        let out = run_arks(
            root,
            &[
                "lease",
                "check",
                "--lease-endpoint",
                "http://127.0.0.1:1",
                "--lease-token",
                bad_tok,
                "--symbol",
                "src/lib.rs#fn:alpha",
            ],
            &[],
        );
        assert!(
            !out.status.success(),
            "invalid lease token must be rejected: {bad_tok:?}"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !bad_tok.trim().is_empty() {
            assert!(
                !stderr.contains("secret"),
                "error output must never echo token contents: {stderr}"
            );
        }
    }

    // 5. Reject unknown positional arguments and require at least one selector (`--path`/`--symbol`/`--change`).
    let out_pos = run_arks(
        root,
        &[
            "lease",
            "check",
            "unexpected-positional",
            "--path",
            "src/lib.rs",
        ],
        &[],
    );
    assert!(
        !out_pos.status.success(),
        "unknown positional argument must be rejected"
    );

    let out_empty = run_arks(root, &["lease", "check", "--holder", "agent-a"], &[]);
    assert!(
        !out_empty.status.success(),
        "lease check without any selector must be rejected"
    );
}

#[test]
fn remote_lease_ipv6_schemes_normalization_redirects_precedence_and_limits() {
    let dir = init_kinetic_repo();
    let root = dir.path();

    // 1. Explicit IPv6 loopback `http://[::1]:<port>` succeeds when IPv6 loopback is available.
    if let Ok((v6_url, rx_v6, h_v6)) = spawn_one_shot_http_server_on(
        "[::1]:0",
        "200 OK",
        Vec::new(),
        r#"{"ok":true,"conflicts":false,"diagnostics":[]}"#.to_string(),
    ) {
        let out_v6 = assert_ok(
            &run_arks(
                root,
                &[
                    "lease",
                    "check",
                    "--lease-endpoint",
                    &v6_url,
                    "--holder",
                    "agent-v6",
                    "--symbol",
                    "src/lib.rs#fn:alpha",
                    "--json",
                ],
                &[],
            ),
            "remote lease check over [::1]",
        );
        let req_v6 = rx_v6.recv().unwrap();
        h_v6.join().unwrap();
        assert!(req_v6.request_line.starts_with("POST /api/v1/lease/check "));
        let v_v6: serde_json::Value = serde_json::from_str(&out_v6).unwrap();
        assert_eq!(v_v6["ok"], true);
        assert_eq!(v_v6["remote"]["checked"], true);
    }

    // 2. Reject plaintext IPv6 zone-ids, non-loopback/mapped IPv6, trailing-dot hosts,
    //    unsupported schemes, missing schemes, and malformed IPv6 brackets.
    for bad_endpoint in [
        "http://[::1%25eth0]:8080",
        "http://[::1%lo0]:8080",
        "http://[fe80::1]:8080",
        "http://[::ffff:127.0.0.1]:8080",
        "http://[0:0:0:0:0:0:0:1]:8080",
        "http://127.0.0.1.:8080",
        "http://localhost.:8080",
        "ftp://127.0.0.1:8080",
        "file:///etc/passwd",
        "127.0.0.1:8080",
        "https://[::1",
        "https://[]",
        "https://[::1]:99999",
        "https://[::1]extra",
        "http://::1:8080",
    ] {
        let out = run_arks(
            root,
            &[
                "lease",
                "check",
                "--lease-endpoint",
                bad_endpoint,
                "--symbol",
                "src/lib.rs#fn:alpha",
            ],
            &[],
        );
        assert!(
            !out.status.success(),
            "endpoint must be rejected fail-closed: {bad_endpoint}"
        );
    }

    // 3. Path normalization: trailing slash, already-suffixed trailing slash, and subpath prefix.
    for (suffix, expected_path) in [
        ("/", "/api/v1/lease/check"),
        ("/api/v1/lease/check/", "/api/v1/lease/check"),
        ("/v1-proxy", "/v1-proxy/api/v1/lease/check"),
    ] {
        let (base_url, rx_norm, h_norm) = spawn_one_shot_http_server(
            "200 OK",
            r#"{"ok":true,"conflicts":false,"diagnostics":[]}"#.to_string(),
        );
        let passed_url = format!("{base_url}{suffix}");
        let out_norm = assert_ok(
            &run_arks(
                root,
                &[
                    "lease",
                    "check",
                    "--lease-endpoint",
                    &passed_url,
                    "--symbol",
                    "src/lib.rs#fn:alpha",
                    "--json",
                ],
                &[],
            ),
            "normalized endpoint path",
        );
        let req_norm = rx_norm.recv().unwrap();
        h_norm.join().unwrap();
        assert!(
            req_norm
                .request_line
                .starts_with(&format!("POST {expected_path} ")),
            "expected POST {expected_path}, got: {}",
            req_norm.request_line
        );
        let v_norm: serde_json::Value = serde_json::from_str(&out_norm).unwrap();
        assert_eq!(
            v_norm["remote"]["endpoint"],
            format!("{base_url}{expected_path}")
        );
    }

    // 4. 3xx redirect fails closed and never hits redirect target.
    let target_listener = TcpListener::bind("127.0.0.1:0").expect("bind unused target");
    let target_addr = target_listener.local_addr().expect("target addr");
    let (tx_target, rx_target) = mpsc::channel::<()>();
    thread::spawn(move || {
        if target_listener.accept().is_ok() {
            let _ = tx_target.send(());
        }
    });
    let redirect_target = format!("http://{target_addr}/api/v1/lease/check");
    let (redir_url, rx_redir, h_redir) = spawn_one_shot_http_server_on(
        "127.0.0.1:0",
        "302 Found",
        vec![format!("Location: {redirect_target}")],
        "{}".to_string(),
    )
    .expect("bind redirect server");
    let out_redir = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &redir_url,
            "--symbol",
            "src/lib.rs#fn:alpha",
        ],
        &[],
    );
    let _ = rx_redir.recv().unwrap();
    h_redir.join().unwrap();
    assert!(!out_redir.status.success(), "3xx redirect must fail closed");
    let stderr_redir = String::from_utf8_lossy(&out_redir.stderr);
    assert!(
        stderr_redir.contains("redirects are disabled"),
        "expected redirect rejection message, got: {stderr_redir}"
    );
    assert!(
        rx_target.try_recv().is_err(),
        "redirect target must receive 0 requests"
    );

    // 5. Precedence (`--lease-endpoint` > `ARKS_LEASE_ENDPOINT` > `arks.lease.endpoint`)
    //    and `ARKS_LEASE_TOKEN` env var + redaction.
    assert_ok(
        &run_arks(
            root,
            &["config", "arks.lease.endpoint", "http://127.0.0.1:1"],
            &[],
        ),
        "set config fallback endpoint",
    );
    let (cli_wins_url, rx_cli_wins, h_cli_wins) = spawn_one_shot_http_server(
        "200 OK",
        r#"{"ok":true,"conflicts":false,"diagnostics":[]}"#.to_string(),
    );
    assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "check",
                "--lease-endpoint",
                &cli_wins_url,
                "--symbol",
                "src/lib.rs#fn:alpha",
                "--json",
            ],
            &[
                ("ARKS_LEASE_ENDPOINT", "http://127.0.0.1:2"),
                ("ARKS_LEASE_TOKEN", "env-secret-token"),
            ],
        ),
        "--lease-endpoint wins over env and config; ARKS_LEASE_TOKEN forwards Bearer",
    );
    let req_cli_wins = rx_cli_wins.recv().unwrap();
    h_cli_wins.join().unwrap();
    assert!(
        req_cli_wins
            .headers
            .to_ascii_lowercase()
            .contains("authorization: bearer env-secret-token"),
        "expected ARKS_LEASE_TOKEN Bearer header in:\n{}",
        req_cli_wins.headers
    );

    for bad_env_tok in ["env-secret\nbad", "   "] {
        let out_tok = run_arks(
            root,
            &[
                "lease",
                "check",
                "--lease-endpoint",
                "http://127.0.0.1:1",
                "--symbol",
                "src/lib.rs#fn:alpha",
            ],
            &[("ARKS_LEASE_TOKEN", bad_env_tok)],
        );
        assert!(
            !out_tok.status.success(),
            "invalid ARKS_LEASE_TOKEN must fail closed"
        );
        let stderr = String::from_utf8_lossy(&out_tok.stderr);
        assert!(
            !stderr.contains("env-secret"),
            "error must never echo ARKS_LEASE_TOKEN contents: {stderr}"
        );
    }

    // 6. Response validation: HTTP 200 with conflicts:true, missing conflicts, HTTP 403, >1 MiB body.
    let (c200_url, _rx_c200, h_c200) = spawn_one_shot_http_server(
        "200 OK",
        r#"{"ok":false,"conflicts":true,"diagnostics":[]}"#.to_string(),
    );
    let out_c200 = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &c200_url,
            "--symbol",
            "src/lib.rs#fn:alpha",
            "--json",
        ],
        &[],
    );
    h_c200.join().unwrap();
    assert!(!out_c200.status.success());
    let v_c200: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out_c200.stdout)).unwrap();
    assert_eq!(v_c200["ok"], false);
    assert_eq!(v_c200["conflicts"], true);

    let (missing_url, _rx_missing, h_missing) =
        spawn_one_shot_http_server("200 OK", r#"{"ok":true}"#.to_string());
    let out_missing = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &missing_url,
            "--symbol",
            "src/lib.rs#fn:alpha",
        ],
        &[],
    );
    h_missing.join().unwrap();
    assert!(!out_missing.status.success());
    assert!(
        String::from_utf8_lossy(&out_missing.stderr).contains("conflicts"),
        "expected missing conflicts error"
    );

    let (f403_url, _rx_403, h_403) =
        spawn_one_shot_http_server("403 Forbidden", r#"{"error":"forbidden"}"#.to_string());
    let out_403 = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &f403_url,
            "--symbol",
            "src/lib.rs#fn:alpha",
        ],
        &[],
    );
    h_403.join().unwrap();
    assert!(!out_403.status.success());
    assert!(
        String::from_utf8_lossy(&out_403.stderr).contains("unexpected HTTP 403"),
        "expected unexpected HTTP 403 error"
    );

    let big_body = format!(
        r#"{{"ok":true,"conflicts":false,"pad":"{}"}}"#,
        "a".repeat(1_048_600)
    );
    let (big_url, _rx_big, h_big) = spawn_one_shot_http_server("200 OK", big_body);
    let out_big = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &big_url,
            "--symbol",
            "src/lib.rs#fn:alpha",
        ],
        &[],
    );
    h_big.join().unwrap();
    assert!(!out_big.status.success());
    assert!(
        String::from_utf8_lossy(&out_big.stderr).contains("exceeded 1048576 bytes"),
        "expected 1 MiB response limit error, got: {}",
        String::from_utf8_lossy(&out_big.stderr)
    );

    // 7. Non-`--json` human-readable output (clear & conflict) and local-first short-circuit.
    let (human_ok_url, _rx_hok, h_hok) = spawn_one_shot_http_server(
        "200 OK",
        r#"{"ok":true,"conflicts":false,"diagnostics":[]}"#.to_string(),
    );
    let out_hok = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "check",
                "--lease-endpoint",
                &human_ok_url,
                "--symbol",
                "src/lib.rs#fn:alpha",
            ],
            &[],
        ),
        "human-readable remote clear output",
    );
    h_hok.join().unwrap();
    assert!(out_hok.contains("OK: no conflicting intent leases (local + remote checked)"));

    let (human_c_url, _rx_hc, h_hc) = spawn_one_shot_http_server(
        "409 Conflict",
        r#"{"ok":false,"conflicts":true,"diagnostics":[]}"#.to_string(),
    );
    let out_hc = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &human_c_url,
            "--symbol",
            "src/lib.rs#fn:alpha",
        ],
        &[],
    );
    h_hc.join().unwrap();
    assert!(!out_hc.status.success());
    assert!(
        String::from_utf8_lossy(&out_hc.stderr).contains("remote lease conflict (HTTP 409)"),
        "expected human-readable remote conflict stderr"
    );

    // Local active lease conflict short-circuits before contacting remote coordinator.
    assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "acquire",
                "--symbol",
                "src/lib.rs#fn:alpha",
                "--holder",
                "agent-local-holder",
                "--ttl",
                "120",
            ],
            &[],
        ),
        "acquire local lease before short-circuit check",
    );
    let unused_listener = TcpListener::bind("127.0.0.1:0").expect("bind unused remote");
    let unused_addr = unused_listener.local_addr().expect("unused addr");
    let (tx_unused, rx_unused) = mpsc::channel::<()>();
    thread::spawn(move || {
        if unused_listener.accept().is_ok() {
            let _ = tx_unused.send(());
        }
    });
    let out_local_hit = run_arks(
        root,
        &[
            "lease",
            "check",
            "--lease-endpoint",
            &format!("http://{unused_addr}"),
            "--holder",
            "agent-other",
            "--symbol",
            "src/lib.rs#fn:alpha",
            "--json",
        ],
        &[],
    );
    assert!(
        !out_local_hit.status.success(),
        "local conflict must fail closed"
    );
    assert!(
        rx_unused.try_recv().is_err(),
        "local conflict must short-circuit without calling remote endpoint"
    );
}
