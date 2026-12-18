//! Gate `G66` E2E integration tests for the built-in MCP server (`arks mcp serve`):
//! - `--stdio` transport (both `Content-Length` LSP framing and line-delimited JSON-RPC)
//! - `--http <addr>` transport (`POST /`, `POST /mcp`, `GET /health`, `--once`)
//! - Full MCP lifecycle (`initialize`, `notifications/initialized`, `ping`, `tools/list`,
//!   `tools/call`, `resources/list`, `resources/read`)
//! - Read-only vs `--allow-write` policy enforcement (fail-closed `-32001`)
//! - Repo-root path confinement (`..`, percent-encoded traversal, leading `/`, `.git/*`,
//!   and symlinks resolving outside canonical repo root)
//! - Off-loopback `--http` mandatory bearer auth fail-closed pre-bind check
//! - Constant-time bearer auth rejection (`401`) and acceptance (`200`)
//! - Strict `arks`-only personality guard (`ARKS_PERSONALITY=git` and `argv0=git` exit non-zero)

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, personality: &str, args: &[&str]) -> std::process::Output {
    Command::new(arks_bin())
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", personality)
        .env("GIT_AUTHOR_NAME", "G66 MCP")
        .env("GIT_AUTHOR_EMAIL", "g66-mcp-local")
        .env("GIT_COMMITTER_NAME", "G66 MCP")
        .env("GIT_COMMITTER_EMAIL", "g66-mcp-local")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn seed_kinetic_repo(dir: &Path) {
    assert!(
        run_arks(dir, "arks", &["init", "-b", "main"])
            .status
            .success()
    );
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/app.txt"), b"line one\nline two\n").unwrap();
    assert!(run_arks(dir, "arks", &["add", "."]).status.success());
    assert!(
        run_arks(dir, "arks", &["commit", "-m", "initial seed"])
            .status
            .success()
    );
    assert!(
        run_arks(dir, "arks", &["kinetic", "enable"])
            .status
            .success()
    );
}

fn spawn_stdio_server(repo: &Path, extra_args: &[&str]) -> Child {
    Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .env("GIT_AUTHOR_NAME", "G66 MCP")
        .env("GIT_AUTHOR_EMAIL", "g66-mcp-local")
        .env("GIT_COMMITTER_NAME", "G66 MCP")
        .env("GIT_COMMITTER_EMAIL", "g66-mcp-local")
        .args(["mcp", "serve", "--stdio", "--repo"])
        .arg(repo)
        .args(extra_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp stdio server")
}

fn write_cl_frame(w: &mut impl Write, payload: &Value) {
    let body = serde_json::to_string(payload).unwrap();
    write!(w, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
    w.flush().unwrap();
}

fn read_cl_frame(r: &mut impl BufRead) -> Value {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        assert!(r.read_line(&mut line).unwrap() > 0, "unexpected EOF");
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if content_length.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = Some(v.trim().parse().unwrap());
        }
    }
    let mut buf = vec![0u8; content_length.expect("Content-Length")];
    r.read_exact(&mut buf).unwrap();
    serde_json::from_slice(&buf).unwrap()
}

fn rpc_ndjson(
    w: &mut impl Write,
    r: &mut impl BufRead,
    id: i64,
    method: &str,
    params: Option<Value>,
) -> Value {
    let req = match params {
        Some(p) => json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": p }),
        None => json!({ "jsonrpc": "2.0", "id": id, "method": method }),
    };
    writeln!(w, "{}", serde_json::to_string(&req).unwrap()).unwrap();
    w.flush().unwrap();
    let mut line = String::new();
    assert!(r.read_line(&mut line).unwrap() > 0, "unexpected EOF");
    serde_json::from_str(line.trim()).unwrap()
}

fn call_tool_ndjson(
    w: &mut impl Write,
    r: &mut impl BufRead,
    id: i64,
    name: &str,
    arguments: Value,
) -> Value {
    rpc_ndjson(
        w,
        r,
        id,
        "tools/call",
        Some(json!({ "name": name, "arguments": arguments })),
    )
}

fn spawn_http_server(repo: &Path, extra_args: &[&str]) -> (Child, String) {
    let mut child = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .env("GIT_AUTHOR_NAME", "G66 MCP")
        .env("GIT_AUTHOR_EMAIL", "g66-mcp-local")
        .env("GIT_COMMITTER_NAME", "G66 MCP")
        .env("GIT_COMMITTER_EMAIL", "g66-mcp-local")
        .env_remove("ARKS_MCP_AUTH_TOKEN")
        .args(["mcp", "serve", "--repo"])
        .arg(repo)
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp http server");
    let mut reader = BufReader::new(child.stderr.take().expect("stderr"));
    let mut line = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    let addr = loop {
        assert!(Instant::now() < deadline, "timed out waiting for HTTP bind");
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "early exit");
        if let Some(rest) = line
            .trim()
            .strip_prefix("arks mcp serve listening on http://")
        {
            break rest.to_string();
        }
    };
    (child, addr)
}

fn send_http(
    addr: &str,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let payload = body.unwrap_or("");
    let auth_hdr = auth
        .map(|t| format!("Authorization: {t}\r\n"))
        .unwrap_or_default();
    let ct_hdr = if body.is_some() {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        )
    } else {
        "Content-Length: 0\r\n".to_string()
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{auth_hdr}{ct_hdr}Connection: close\r\n\r\n{payload}"
    );
    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, resp_body) = text.split_once("\r\n\r\n").expect("valid HTTP response");
    let code = head
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse()
        .unwrap_or(0);
    (code, resp_body.to_string())
}

#[test]
fn g66_mcp_stdio_lifecycle_read_and_write_tools_e2e() {
    let dir = TempDir::new().unwrap();
    seed_kinetic_repo(dir.path());
    fs::write(
        dir.path().join("src/app.txt"),
        b"line one\nline two edited\n",
    )
    .unwrap();

    let mut child = spawn_stdio_server(dir.path(), &["--allow-write"]);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    // 1. initialize (Content-Length framing) + silent notifications/initialized + ping (NDJSON).
    write_cl_frame(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
    );
    let init_resp = read_cl_frame(&mut stdout);
    assert_eq!(init_resp["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "arks-mcp");

    write_cl_frame(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );
    let ping_resp = rpc_ndjson(&mut stdin, &mut stdout, 2, "ping", None);
    assert_eq!(ping_resp["id"], 2);
    assert_eq!(ping_resp["result"], json!({}));

    // 2. tools/list in --allow-write mode verifies all 23 tools (12 ro + 11 rw).
    let tools_resp = rpc_ndjson(&mut stdin, &mut stdout, 3, "tools/list", None);
    let tools_arr = tools_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_arr.len(), 23);
    for expected in [
        "arks_status",
        "arks_smartlog",
        "arks_revset",
        "arks_diff",
        "arks_conflict_list",
        "arks_lease_check",
        "arks_lane_list",
        "arks_lane_status",
        "arks_op_log",
        "arks_lease_list",
        "arks_sandbox_list",
        "arks_policy_show",
        "arks_draft",
        "arks_amend",
        "arks_conflict_resolve",
        "arks_sandbox_spawn",
        "arks_sandbox_write",
        "arks_sandbox_promote",
        "arks_sandbox_discard",
        "arks_lease_acquire",
        "arks_lease_renew",
        "arks_lease_release",
        "arks_undo",
    ] {
        assert!(
            tools_arr.iter().any(|t| t["name"] == expected),
            "missing {expected}"
        );
    }

    // 3. resources/list & resources/read (status + confined file).
    let res_list = rpc_ndjson(&mut stdin, &mut stdout, 4, "resources/list", None);
    let uris: Vec<&str> = res_list["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    assert!(uris.contains(&"arks://repo/status"));
    assert!(uris.contains(&"arks://repo/smartlog"));
    assert!(uris.contains(&"arks://repo/conflicts"));
    assert!(uris.contains(&"arks://repo/file/src/app.txt"));

    let st_res = rpc_ndjson(
        &mut stdin,
        &mut stdout,
        5,
        "resources/read",
        Some(json!({ "uri": "arks://repo/status" })),
    );
    let st_json: Value =
        serde_json::from_str(st_res["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(st_json["kinetic_enabled"], true);

    let file_res = rpc_ndjson(
        &mut stdin,
        &mut stdout,
        6,
        "resources/read",
        Some(json!({ "uri": "arks://repo/file/src/app.txt" })),
    );
    assert_eq!(
        file_res["result"]["contents"][0]["text"],
        "line one\nline two edited\n"
    );

    // 4. All 6 read tools.
    let st_call = call_tool_ndjson(&mut stdin, &mut stdout, 7, "arks_status", json!({}));
    assert_eq!(st_call["result"]["isError"], false);
    assert_eq!(
        st_call["result"]["structuredContent"]["kinetic_enabled"],
        true
    );

    let diff_call = call_tool_ndjson(&mut stdin, &mut stdout, 8, "arks_diff", json!({}));
    assert_eq!(diff_call["result"]["isError"], false);
    assert!(
        diff_call["result"]["structuredContent"]["patch"]
            .as_str()
            .unwrap()
            .contains("+line two edited")
    );

    let sl_call = call_tool_ndjson(&mut stdin, &mut stdout, 9, "arks_smartlog", json!({}));
    assert!(
        !sl_call["result"]["structuredContent"]["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let rv_call = call_tool_ndjson(
        &mut stdin,
        &mut stdout,
        10,
        "arks_revset",
        json!({ "expr": "trunk() | @" }),
    );
    assert!(
        rv_call["result"]["structuredContent"]["count"]
            .as_u64()
            .unwrap()
            >= 1
    );

    let cf_call = call_tool_ndjson(&mut stdin, &mut stdout, 11, "arks_conflict_list", json!({}));
    assert_eq!(cf_call["result"]["isError"], false);

    // 5. Write tools: lease acquire -> conflict check -> release.
    let acq = call_tool_ndjson(
        &mut stdin,
        &mut stdout,
        12,
        "arks_lease_acquire",
        json!({ "path": "src/app.txt", "holder": "agent-alpha", "ttl_secs": 120, "intent": "edit app" }),
    );
    assert_eq!(acq["result"]["isError"], false);
    let rid = acq["result"]["structuredContent"]["resource_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(rid, "path:src/app.txt");

    let chk1 = call_tool_ndjson(
        &mut stdin,
        &mut stdout,
        13,
        "arks_lease_check",
        json!({ "holder": "agent-beta", "paths": ["src/app.txt"] }),
    );
    assert_eq!(chk1["result"]["structuredContent"]["has_conflict"], true);

    let rel = call_tool_ndjson(
        &mut stdin,
        &mut stdout,
        14,
        "arks_lease_release",
        json!({ "resource_id": rid, "holder": "agent-alpha" }),
    );
    assert_eq!(rel["result"]["isError"], false);

    let chk2 = call_tool_ndjson(
        &mut stdin,
        &mut stdout,
        15,
        "arks_lease_check",
        json!({ "holder": "agent-beta", "paths": ["src/app.txt"] }),
    );
    assert_eq!(chk2["result"]["structuredContent"]["has_conflict"], false);

    // 6. Write tools: arks_draft -> arks_amend -> arks_sandbox_spawn -> arks_sandbox_promote.
    let draft = call_tool_ndjson(
        &mut stdin,
        &mut stdout,
        16,
        "arks_draft",
        json!({ "message": "mcp draft one" }),
    );
    assert_eq!(draft["result"]["isError"], false, "draft={draft}");
    let draft_uid = draft["result"]["structuredContent"]["change_uid"]
        .as_str()
        .unwrap()
        .to_string();
    let draft_oid = draft["result"]["structuredContent"]["commit_oid"]
        .as_str()
        .unwrap()
        .to_string();

    let amend = call_tool_ndjson(
        &mut stdin,
        &mut stdout,
        17,
        "arks_amend",
        json!({ "message": "mcp amended one" }),
    );
    assert_eq!(amend["result"]["isError"], false, "amend={amend}");
    assert_eq!(
        amend["result"]["structuredContent"]["change_uid"],
        draft_uid
    );
    assert_ne!(
        amend["result"]["structuredContent"]["commit_oid"],
        draft_oid
    );

    let sbx = call_tool_ndjson(
        &mut stdin,
        &mut stdout,
        18,
        "arks_sandbox_spawn",
        json!({ "name": "mcp-sbx-1", "profile": "core" }),
    );
    assert_eq!(sbx["result"]["isError"], false, "spawn={sbx}");
    assert_eq!(sbx["result"]["structuredContent"]["name"], "mcp-sbx-1");

    let prom = call_tool_ndjson(
        &mut stdin,
        &mut stdout,
        19,
        "arks_sandbox_promote",
        json!({ "name": "mcp-sbx-1" }),
    );
    assert_eq!(prom["result"]["isError"], false, "promote={prom}");
    assert_eq!(
        prom["result"]["structuredContent"]["promoted_sandbox"],
        "mcp-sbx-1"
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn g66_mcp_read_only_policy_and_path_confinement_fail_closed() {
    let outer = TempDir::new().unwrap();
    let repo_dir = outer.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    seed_kinetic_repo(&repo_dir);

    let secret_path = outer.path().join("secret.txt");
    fs::write(&secret_path, b"TOP_SECRET_OUTSIDE_REPO\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret_path, repo_dir.join("escape_link.txt")).unwrap();

    // Read-only server MUST advertise ONLY read-only tools in tools/list (12 ro, 0 rw),
    // allow read tools, and reject all 11 write tools with -32001.
    let mut ro = spawn_stdio_server(&repo_dir, &["--read-only"]);
    let mut ro_in = ro.stdin.take().unwrap();
    let mut ro_out = BufReader::new(ro.stdout.take().unwrap());

    let ro_tools_resp = rpc_ndjson(&mut ro_in, &mut ro_out, 50, "tools/list", None);
    let ro_tools = ro_tools_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(ro_tools.len(), 12, "ro tools/list={ro_tools:?}");
    for t in ro_tools {
        assert_eq!(
            t["annotations"]["readOnlyHint"], true,
            "write tool leaked into --read-only tools/list: {t}"
        );
    }
    for expected_ro in [
        "arks_lane_list",
        "arks_lane_status",
        "arks_op_log",
        "arks_lease_list",
        "arks_sandbox_list",
        "arks_policy_show",
    ] {
        assert!(
            ro_tools.iter().any(|t| t["name"] == expected_ro),
            "missing {expected_ro} in --read-only tools/list"
        );
    }
    let lane_list_resp = call_tool_ndjson(&mut ro_in, &mut ro_out, 51, "arks_lane_list", json!({}));
    assert_eq!(
        lane_list_resp["result"]["structuredContent"]["ok"], true,
        "arks_lane_list={lane_list_resp}"
    );
    let lane_st_resp = call_tool_ndjson(&mut ro_in, &mut ro_out, 52, "arks_lane_status", json!({}));
    assert_eq!(
        lane_st_resp["result"]["structuredContent"]["ok"], true,
        "arks_lane_status={lane_st_resp}"
    );

    for (idx, (tool, args)) in [
        ("arks_draft", json!({ "message": "blocked" })),
        ("arks_amend", json!({ "message": "blocked" })),
        ("arks_sandbox_spawn", json!({ "name": "blocked-sbx" })),
        (
            "arks_sandbox_write",
            json!({ "name": "blocked-sbx", "path": "a.txt", "content": "x" }),
        ),
        ("arks_sandbox_promote", json!({ "name": "blocked-sbx" })),
        ("arks_sandbox_discard", json!({ "name": "blocked-sbx" })),
        (
            "arks_lease_acquire",
            json!({ "path": "src/app.txt", "holder": "agent-ro" }),
        ),
        (
            "arks_lease_renew",
            json!({ "path": "src/app.txt", "holder": "agent-ro" }),
        ),
        (
            "arks_lease_release",
            json!({ "resource_id": "path:src/app.txt", "holder": "agent-ro" }),
        ),
        (
            "arks_conflict_resolve",
            json!({ "path": "src/app.txt", "content": "x" }),
        ),
        ("arks_undo", json!({ "steps": 1 })),
    ]
    .into_iter()
    .enumerate()
    {
        let resp = call_tool_ndjson(&mut ro_in, &mut ro_out, (idx + 1) as i64, tool, args);
        assert_eq!(resp["error"]["code"], -32001, "tool={tool} resp={resp}");
    }

    // Path traversal & symlink escape rejected in resources/read.
    for (idx, uri) in [
        "arks://repo/file/../secret.txt",
        "arks://repo/file/%2e%2e%2fsecret.txt",
        "arks://repo/file//etc/passwd",
        "arks://repo/file/.git/config",
    ]
    .iter()
    .enumerate()
    {
        let resp = rpc_ndjson(
            &mut ro_in,
            &mut ro_out,
            100 + idx as i64,
            "resources/read",
            Some(json!({ "uri": uri })),
        );
        assert_eq!(resp["error"]["code"], -32001, "uri={uri} resp={resp}");
    }
    #[cfg(unix)]
    {
        let sym = rpc_ndjson(
            &mut ro_in,
            &mut ro_out,
            150,
            "resources/read",
            Some(json!({ "uri": "arks://repo/file/escape_link.txt" })),
        );
        assert_eq!(sym["error"]["code"], -32001, "sym={sym}");
    }
    drop(ro_in);
    assert!(ro.wait().unwrap().success());

    // Even with --allow-write, path traversal and symlink escapes MUST fail closed (-32001).
    let mut rw = spawn_stdio_server(&repo_dir, &["--allow-write"]);
    let mut rw_in = rw.stdin.take().unwrap();
    let mut rw_out = BufReader::new(rw.stdout.take().unwrap());
    for (idx, bad_path) in ["../secret.txt", "/etc/passwd", ".git/HEAD"]
        .iter()
        .enumerate()
    {
        let resp = call_tool_ndjson(
            &mut rw_in,
            &mut rw_out,
            200 + idx as i64,
            "arks_conflict_resolve",
            json!({ "path": bad_path, "content": "blocked" }),
        );
        assert_eq!(
            resp["error"]["code"], -32001,
            "bad_path={bad_path} resp={resp}"
        );
    }
    #[cfg(unix)]
    {
        let sym_w = call_tool_ndjson(
            &mut rw_in,
            &mut rw_out,
            210,
            "arks_conflict_resolve",
            json!({ "path": "escape_link.txt", "content": "blocked" }),
        );
        assert_eq!(sym_w["error"]["code"], -32001, "sym_w={sym_w}");
    }
    assert_eq!(
        fs::read(&secret_path).unwrap(),
        b"TOP_SECRET_OUTSIDE_REPO\n"
    );
    drop(rw_in);
    assert!(rw.wait().unwrap().success());
}

#[test]
fn g66_mcp_http_auth_off_loopback_guard_and_endpoints_e2e() {
    let dir = TempDir::new().unwrap();
    seed_kinetic_repo(dir.path());

    // 1. Off-loopback without auth token MUST fail closed before binding.
    let off = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .env_remove("ARKS_MCP_AUTH_TOKEN")
        .args(["mcp", "serve", "--http", "0.0.0.0:0", "--repo"])
        .arg(dir.path())
        .output()
        .expect("spawn off-loopback test");
    assert!(!off.status.success());
    assert!(String::from_utf8_lossy(&off.stderr).contains("--auth-token"));

    // 2. Loopback HTTP server with bearer token.
    let (mut child, addr) = spawn_http_server(
        dir.path(),
        &[
            "--http",
            "127.0.0.1:0",
            "--auth-token",
            "test-secret",
            "--allow-write",
        ],
    );

    let (hc, hb) = send_http(&addr, "GET", "/health", None, None);
    assert_eq!(hc, 200);
    assert!(!hb.contains("test-secret"));
    let hj: Value = serde_json::from_str(&hb).unwrap();
    assert_eq!(hj["ok"], true);
    assert_eq!(hj["auth_required"], true);

    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
    let (c1, b1) = send_http(&addr, "POST", "/mcp", None, Some(&ping));
    assert_eq!(c1, 401);
    assert_eq!(
        serde_json::from_str::<Value>(&b1).unwrap()["error"]["code"],
        -32001
    );

    let (c2, b2) = send_http(
        &addr,
        "POST",
        "/mcp",
        Some("Bearer wrong-secret"),
        Some(&ping),
    );
    assert_eq!(c2, 401);
    assert_eq!(
        serde_json::from_str::<Value>(&b2).unwrap()["error"]["code"],
        -32001
    );

    let (c3, b3) = send_http(
        &addr,
        "POST",
        "/mcp",
        Some("Bearer test-secret"),
        Some(&ping),
    );
    assert_eq!(c3, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&b3).unwrap()["result"],
        json!({})
    );

    let init = json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize" }).to_string();
    let (c4, b4) = send_http(&addr, "POST", "/", Some("Bearer test-secret"), Some(&init));
    assert_eq!(c4, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&b4).unwrap()["result"]["protocolVersion"],
        "2024-11-05"
    );

    let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string();
    let (c5, _) = send_http(
        &addr,
        "POST",
        "/mcp",
        Some("Bearer test-secret"),
        Some(&notif),
    );
    assert_eq!(c5, 202);

    let (c6, b6) = send_http(
        &addr,
        "POST",
        "/mcp",
        Some("Bearer test-secret"),
        Some("{broken"),
    );
    assert_eq!(c6, 400);
    assert_eq!(
        serde_json::from_str::<Value>(&b6).unwrap()["error"]["code"],
        -32700
    );

    let unk = json!({ "jsonrpc": "2.0", "id": 9, "method": "nonexistent/method" }).to_string();
    let (c7, b7) = send_http(
        &addr,
        "POST",
        "/mcp",
        Some("Bearer test-secret"),
        Some(&unk),
    );
    assert_eq!(c7, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&b7).unwrap()["error"]["code"],
        -32601
    );

    let _ = child.kill();
    let _ = child.wait();

    // 3. --once handles 1 MCP POST cleanly and exits 0.
    let (mut once_child, once_addr) =
        spawn_http_server(dir.path(), &["--http", "127.0.0.1:0", "--once"]);
    let (oc, ob) = send_http(&once_addr, "POST", "/mcp", None, Some(&ping));
    assert_eq!(oc, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&ob).unwrap()["result"],
        json!({})
    );
    assert!(once_child.wait().unwrap().success());
}

#[test]
fn g66_mcp_personality_and_flag_guards() {
    let dir = TempDir::new().unwrap();
    seed_kinetic_repo(dir.path());

    assert!(
        !run_arks(dir.path(), "git", &["mcp", "serve"])
            .status
            .success()
    );

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let git_argv0 = Command::new(arks_bin())
            .arg0("git")
            .current_dir(dir.path())
            .env_remove("ARKS_PERSONALITY")
            .args(["mcp", "serve"])
            .output()
            .expect("spawn argv0=git");
        assert!(!git_argv0.status.success());
    }

    assert!(
        !run_arks(
            dir.path(),
            "arks",
            &["mcp", "serve", "--read-only", "--allow-write"]
        )
        .status
        .success()
    );
    assert!(
        !run_arks(
            dir.path(),
            "arks",
            &["mcp", "serve", "--stdio", "--http", "127.0.0.1:0"]
        )
        .status
        .success()
    );
}

fn send_raw_http(addr: &str, raw_req: &[u8]) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(raw_req).unwrap();
    stream.flush().unwrap();
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("expected valid HTTP response, got: {text:?}"));
    let code = head
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse()
        .unwrap_or(0);
    (code, resp_body.to_string())
}

#[test]
fn g66_mcp_http_smuggling_framing_once_and_dns_rebinding_regressions() {
    let dir = TempDir::new().unwrap();
    seed_kinetic_repo(dir.path());
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();

    // 1. Authenticated HTTP server: smuggling, header limits, chunked framing, strict HTTP version.
    let (mut child, addr) = spawn_http_server(
        dir.path(),
        &["--http", "127.0.0.1:0", "--auth-token", "sec-tok"],
    );

    // Duplicate Content-Length -> 400.
    let dup_cl = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nContent-Type: application/json\r\nContent-Length: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ping}",
        ping.len(),
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, dup_cl.as_bytes()).0, 400);

    // Duplicate Authorization -> 400.
    let dup_auth = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer bad\r\nAuthorization: Bearer sec-tok\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ping}",
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, dup_auth.as_bytes()).0, 400);

    // Simultaneous Transfer-Encoding + Content-Length -> 400.
    let te_cl = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nTransfer-Encoding: chunked\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{:x}\r\n{ping}\r\n0\r\n\r\n",
        ping.len(),
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, te_cl.as_bytes()).0, 400);

    // Unknown Transfer-Encoding token -> 400.
    let bad_te = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nTransfer-Encoding: gzip, chunked\r\nConnection: close\r\n\r\n{:x}\r\n{ping}\r\n0\r\n\r\n",
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, bad_te.as_bytes()).0, 400);

    // Whitespace before `:` in header name (RFC 9112 §5.1) -> 400.
    let ws_hdr = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nContent-Length : {}\r\nConnection: close\r\n\r\n{ping}",
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, ws_hdr.as_bytes()).0, 400);

    // Leading `+` in Content-Length -> 400.
    let plus_cl = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nContent-Length: +{}\r\nConnection: close\r\n\r\n{ping}",
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, plus_cl.as_bytes()).0, 400);

    // Unsupported HTTP version -> 400.
    let bad_ver = format!(
        "POST /mcp HTTP/2.0\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ping}",
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, bad_ver.as_bytes()).0, 400);

    // Header overflow (> 64 headers) -> 431 (must NEVER fall through into body parsing).
    let mut many_hdrs = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nContent-Length: {}\r\n",
        ping.len()
    );
    for idx in 0..65 {
        many_hdrs.push_str(&format!("X-Pad-{idx}: v\r\n"));
    }
    many_hdrs.push_str(&format!("\r\n{ping}"));
    assert_eq!(send_raw_http(&addr, many_hdrs.as_bytes()).0, 431);

    // Valid chunked request succeeds with 200.
    let ok_chunked = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{ping}\r\n0\r\n\r\n",
        ping.len()
    );
    let (cc, cb) = send_raw_http(&addr, ok_chunked.as_bytes());
    assert_eq!(cc, 200, "valid chunked body failed: {cb}");

    // Bad chunked framing: missing CRLF after chunk payload -> 400.
    let bad_chunk_delim = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{ping}XX0\r\n\r\n",
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, bad_chunk_delim.as_bytes()).0, 400);

    // Bad chunked framing: missing final empty CRLF trailer terminator -> 400.
    let bad_chunk_trailer = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{ping}\r\n0\r\n",
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, bad_chunk_trailer.as_bytes()).0, 400);

    // Bad chunked framing: leading `+` in chunk size -> 400.
    let plus_chunk = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer sec-tok\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n+{:x}\r\n{ping}\r\n0\r\n\r\n",
        ping.len()
    );
    assert_eq!(send_raw_http(&addr, plus_chunk.as_bytes()).0, 400);

    let _ = child.kill();
    let _ = child.wait();

    // 2. `--once` must survive unauthenticated 401 and malformed 400 probes, then exit cleanly on valid 200.
    let (mut once_child, once_addr) = spawn_http_server(
        dir.path(),
        &[
            "--http",
            "127.0.0.1:0",
            "--auth-token",
            "once-sec",
            "--once",
        ],
    );
    let (u1, _) = send_http(&once_addr, "POST", "/mcp", None, Some(&ping));
    assert_eq!(u1, 401);
    let (u2, _) = send_http(
        &once_addr,
        "POST",
        "/mcp",
        Some("Bearer wrong"),
        Some(&ping),
    );
    assert_eq!(u2, 401);
    let (u3, _) = send_http(
        &once_addr,
        "POST",
        "/mcp",
        Some("Bearer once-sec"),
        Some("{bad-json"),
    );
    assert_eq!(u3, 400);
    let (ok_c, ok_b) = send_http(
        &once_addr,
        "POST",
        "/mcp",
        Some("Bearer once-sec"),
        Some(&ping),
    );
    assert_eq!(ok_c, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&ok_b).unwrap()["result"],
        json!({})
    );
    assert!(once_child.wait().unwrap().success());

    // 3. Loopback `--allow-write` without `--auth-token`: reject DNS-rebinding Host and non-loopback Origin.
    let (mut rw_child, rw_addr) =
        spawn_http_server(dir.path(), &["--http", "127.0.0.1:0", "--allow-write"]);
    let bad_host = format!(
        "POST /mcp HTTP/1.1\r\nHost: evil.example\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ping}",
        ping.len()
    );
    assert_eq!(send_raw_http(&rw_addr, bad_host.as_bytes()).0, 403);

    let bad_origin = format!(
        "POST /mcp HTTP/1.1\r\nHost: {rw_addr}\r\nOrigin: http://evil.example\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ping}",
        ping.len()
    );
    assert_eq!(send_raw_http(&rw_addr, bad_origin.as_bytes()).0, 403);

    let ok_loopback = send_http(&rw_addr, "POST", "/mcp", None, Some(&ping));
    assert_eq!(ok_loopback.0, 200);

    let _ = rw_child.kill();
    let _ = rw_child.wait();
}

#[test]
fn g66_mcp_stdio_oversize_confinement_and_onto_ref_regressions() {
    let dir = TempDir::new().unwrap();
    seed_kinetic_repo(dir.path());

    // 1. Oversized NDJSON line (> 4 MiB) followed by a smuggled `arks_draft` payload MUST emit `-32700`
    //    and abort cleanly WITHOUT executing the smuggled tail request.
    let before_head =
        String::from_utf8_lossy(&run_arks(dir.path(), "arks", &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

    let mut ov = spawn_stdio_server(dir.path(), &["--allow-write"]);
    {
        let mut ov_in = ov.stdin.take().unwrap();
        let padding = "A".repeat(4 * 1024 * 1024 + 128);
        let smuggled = json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": { "name": "arks_draft", "arguments": { "message": "smuggled-draft" } }
        })
        .to_string();
        let _ = writeln!(ov_in, "{{\"pad\":\"{padding}\"}}\n{smuggled}");
        let _ = ov_in.flush();
    }
    let ov_out = ov.wait_with_output().unwrap();
    assert!(ov_out.status.success());
    let lines: Vec<&str> = std::str::from_utf8(&ov_out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "must emit only one -32700 error and not execute tail payload: {lines:?}"
    );
    let err_json: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(err_json["error"]["code"], -32700);
    let after_head =
        String::from_utf8_lossy(&run_arks(dir.path(), "arks", &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
    assert_eq!(
        before_head, after_head,
        "smuggled tail request must NOT have mutated repo"
    );

    // 2. Oversized LSP Content-Length frame followed by smuggled payload emits CL-framed -32700 and aborts.
    let mut ov_cl = spawn_stdio_server(dir.path(), &["--allow-write"]);
    {
        let mut w = ov_cl.stdin.take().unwrap();
        let smuggled = json!({
            "jsonrpc": "2.0",
            "id": 77,
            "method": "tools/call",
            "params": { "name": "arks_draft", "arguments": { "message": "smuggled-cl" } }
        })
        .to_string();
        let _ = write!(w, "Content-Length: 5000000\r\n\r\n{smuggled}\n");
        let _ = w.flush();
    }
    let ov_cl_out = ov_cl.wait_with_output().unwrap();
    assert!(ov_cl_out.status.success());
    let mut cursor = std::io::Cursor::new(&ov_cl_out.stdout);
    let cl_err = read_cl_frame(&mut cursor);
    assert_eq!(cl_err["error"]["code"], -32700);
    assert_eq!(
        cursor.position() as usize,
        ov_cl_out.stdout.len(),
        "no second response should be emitted after oversize Content-Length"
    );

    // 3. Confinement (`./C:/secret`, `sub/D:evil`, `.git.`, `.. `) + malformed `:` non-LSP line
    //    + `arks_sandbox_promote --onto refs/tags/v1` confinement.
    let mut rw = spawn_stdio_server(dir.path(), &["--allow-write"]);
    let mut rw_in = rw.stdin.take().unwrap();
    let mut rw_out = BufReader::new(rw.stdout.take().unwrap());

    // Malformed non-JSON line with `:` must NOT hang in LSP header mode; returns -32700 and stays usable.
    writeln!(rw_in, "not-a-header: malformed-json").unwrap();
    rw_in.flush().unwrap();
    let mut bad_line_resp = String::new();
    rw_out.read_line(&mut bad_line_resp).unwrap();
    let bad_line_val: Value = serde_json::from_str(bad_line_resp.trim()).unwrap();
    assert_eq!(bad_line_val["error"]["code"], -32700);
    let ping_after = rpc_ndjson(&mut rw_in, &mut rw_out, 1, "ping", None);
    assert_eq!(ping_after["result"], json!({}));

    for (idx, bad_path) in [
        "./C:/secret",
        "sub/D:evil",
        ".git./config",
        ".GIT. /HEAD",
        ".. /secret.txt",
        ".../secret.txt",
    ]
    .iter()
    .enumerate()
    {
        let r_read = rpc_ndjson(
            &mut rw_in,
            &mut rw_out,
            10 + idx as i64,
            "resources/read",
            Some(json!({ "uri": format!("arks://repo/file/{bad_path}") })),
        );
        assert_eq!(
            r_read["error"]["code"], -32001,
            "resources/read must reject {bad_path}: {r_read}"
        );
        let r_write = call_tool_ndjson(
            &mut rw_in,
            &mut rw_out,
            30 + idx as i64,
            "arks_conflict_resolve",
            json!({ "path": bad_path, "content": "blocked" }),
        );
        assert_eq!(
            r_write["error"]["code"], -32001,
            "arks_conflict_resolve must reject {bad_path}: {r_write}"
        );
    }

    // Spawn sandbox and verify `--onto` rejects non-`refs/heads/` and invalid ref syntax.
    let sp = call_tool_ndjson(
        &mut rw_in,
        &mut rw_out,
        50,
        "arks_sandbox_spawn",
        json!({ "name": "sbx-onto-guard" }),
    );
    assert_eq!(sp["result"]["isError"], false, "spawn={sp}");

    for (idx, bad_onto) in [
        "refs/tags/v1",
        "refs/notes/arks/meta",
        "refs/arks/kinetic/head",
        "feat//bad",
        "feat@{0}",
        "feat.lock",
        "-leading-dash",
    ]
    .iter()
    .enumerate()
    {
        let pr = call_tool_ndjson(
            &mut rw_in,
            &mut rw_out,
            60 + idx as i64,
            "arks_sandbox_promote",
            json!({ "name": "sbx-onto-guard", "onto": bad_onto }),
        );
        assert_eq!(
            pr["error"]["code"], -32602,
            "sandbox promote must reject onto={bad_onto}: {pr}"
        );
    }
    assert!(
        !dir.path().join(".git/refs/tags/v1").exists(),
        "refs/tags/v1 must not be created"
    );

    // Valid branch target under `refs/heads/` still succeeds.
    let pr_ok = call_tool_ndjson(
        &mut rw_in,
        &mut rw_out,
        80,
        "arks_sandbox_promote",
        json!({ "name": "sbx-onto-guard", "onto": "refs/heads/promoted-ok" }),
    );
    assert_eq!(pr_ok["result"]["isError"], false, "promote ok={pr_ok}");

    drop(rw_in);
    assert!(rw.wait().unwrap().success());
}

#[test]
fn g66_mcp_conflict_resolve_non_wc_preserves_working_tree_and_descendant_uid() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    assert!(
        run_arks(root, "arks", &["init", "-b", "main"])
            .status
            .success()
    );
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/app.txt"), b"base\n").unwrap();
    assert!(run_arks(root, "arks", &["add", "."]).status.success());
    assert!(
        run_arks(root, "arks", &["commit", "-m", "base"])
            .status
            .success()
    );
    assert!(
        run_arks(root, "arks", &["checkout", "-b", "side"])
            .status
            .success()
    );
    fs::write(root.join("src/app.txt"), b"side-version\n").unwrap();
    assert!(run_arks(root, "arks", &["add", "."]).status.success());
    assert!(
        run_arks(root, "arks", &["commit", "-m", "side"])
            .status
            .success()
    );
    assert!(
        run_arks(root, "arks", &["checkout", "main"])
            .status
            .success()
    );
    fs::write(root.join("src/app.txt"), b"main-version\n").unwrap();
    assert!(run_arks(root, "arks", &["add", "."]).status.success());
    assert!(
        run_arks(root, "arks", &["commit", "-m", "main"])
            .status
            .success()
    );
    assert!(
        run_arks(root, "arks", &["kinetic", "enable"])
            .status
            .success()
    );

    // Create algebraic conflict commit C1 via compose.
    let comp = run_arks(
        root,
        "arks",
        &["compose", "main", "side", "-m", "conflict-c1"],
    );
    assert!(comp.status.success(), "compose failed: {:?}", comp);

    let mut rw = spawn_stdio_server(root, &["--allow-write"]);
    let mut rw_in = rw.stdin.take().unwrap();
    let mut rw_out = BufReader::new(rw.stdout.take().unwrap());

    let cl = call_tool_ndjson(&mut rw_in, &mut rw_out, 1, "arks_conflict_list", json!({}));
    let c1_oid = cl["result"]["structuredContent"]["kinetic_conflicts"][0]["commit_oid"]
        .as_str()
        .unwrap()
        .to_string();

    // Case A: Switch `@` to an unrelated draft based on `main` with distinct file contents.
    let d_unrel = call_tool_ndjson(
        &mut rw_in,
        &mut rw_out,
        2,
        "arks_draft",
        json!({ "base": "main", "message": "unrelated-wc" }),
    );
    assert_eq!(d_unrel["result"]["isError"], false, "draft={d_unrel}");
    fs::write(root.join("src/app.txt"), b"unrelated-wc-content\n").unwrap();
    let am_unrel = call_tool_ndjson(
        &mut rw_in,
        &mut rw_out,
        3,
        "arks_amend",
        json!({ "message": "unrelated-wc" }),
    );
    assert_eq!(am_unrel["result"]["isError"], false, "amend={am_unrel}");
    let wc_oid_before = am_unrel["result"]["structuredContent"]["commit_oid"]
        .as_str()
        .unwrap()
        .to_string();

    // Resolve non-`@` commit C1 with explicit `content`: must NOT clobber `@` or working tree!
    let res_a = call_tool_ndjson(
        &mut rw_in,
        &mut rw_out,
        4,
        "arks_conflict_resolve",
        json!({ "rev": c1_oid, "path": "src/app.txt", "content": "resolved-c1\n" }),
    );
    assert_eq!(res_a["result"]["isError"], false, "resolve A={res_a}");
    assert_eq!(
        fs::read_to_string(root.join("src/app.txt")).unwrap(),
        "unrelated-wc-content\n",
        "resolving non-@ commit must NOT clobber working tree file"
    );
    let st_after_a = call_tool_ndjson(&mut rw_in, &mut rw_out, 5, "arks_status", json!({}));
    assert_eq!(
        st_after_a["result"]["structuredContent"]["head_oid"], wc_oid_before,
        "resolving unrelated commit must NOT move @ / HEAD"
    );

    // Case B: Create a second conflicted commit C2 and a child draft `@` directly on top of C2.
    let comp2 = run_arks(
        root,
        "arks",
        &["compose", "main", "side", "-m", "conflict-c2"],
    );
    assert!(comp2.status.success(), "compose 2 failed: {:?}", comp2);
    let cl2 = call_tool_ndjson(&mut rw_in, &mut rw_out, 6, "arks_conflict_list", json!({}));
    let c2_oid = cl2["result"]["structuredContent"]["kinetic_conflicts"][0]["commit_oid"]
        .as_str()
        .unwrap()
        .to_string();
    let c2_uid = cl2["result"]["structuredContent"]["kinetic_conflicts"][0]["change_uid"]
        .as_str()
        .unwrap()
        .to_string();

    let child_draft = call_tool_ndjson(
        &mut rw_in,
        &mut rw_out,
        7,
        "arks_draft",
        json!({ "base": c2_oid, "message": "child-on-c2" }),
    );
    assert_eq!(
        child_draft["result"]["isError"], false,
        "child={child_draft}"
    );
    let child_uid = child_draft["result"]["structuredContent"]["change_uid"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(child_uid, c2_uid);

    // Resolve parent C2 while `@` is its descendant: `@` is restacked and MUST preserve `child_uid`!
    let res_b = call_tool_ndjson(
        &mut rw_in,
        &mut rw_out,
        8,
        "arks_conflict_resolve",
        json!({ "rev": c2_oid, "path": "src/app.txt", "content": "resolved-c2\n" }),
    );
    assert_eq!(res_b["result"]["isError"], false, "resolve B={res_b}");
    assert!(
        res_b["result"]["structuredContent"]["restacked_descendants"]
            .as_u64()
            .unwrap()
            >= 1
    );
    let sl = call_tool_ndjson(
        &mut rw_in,
        &mut rw_out,
        9,
        "arks_smartlog",
        json!({ "all": true }),
    );
    let current_entry = sl["result"]["structuredContent"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["is_current"] == true)
        .expect("current @ entry in smartlog");
    assert_eq!(
        current_entry["change_uid"], child_uid,
        "restacking descendant @ must preserve @'s own ChangeUid, not overwrite with parent's ChangeUid"
    );

    drop(rw_in);
    assert!(rw.wait().unwrap().success());
}
