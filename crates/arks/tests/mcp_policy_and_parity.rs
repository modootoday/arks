//! Integration tests for Batch 5 MCP policy/lease enforcement, machine-readable
//! error codes, 8 new Kinetic/Lease tools, and CLI explain-effects parity.

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

struct McpFixture {
    _tmp: TempDir,
    repo: PathBuf,
    git_config: PathBuf,
}

impl McpFixture {
    fn new() -> Self {
        let tmp = TempDir::new().expect("create temp dir");
        let repo = tmp.path().join("repo");
        let git_config = tmp.path().join("empty.gitconfig");
        fs::create_dir_all(repo.join("src")).expect("create src");
        fs::write(&git_config, b"").expect("write empty gitconfig");

        let f = Self {
            _tmp: tmp,
            repo,
            git_config,
        };
        f.run_ok(&["init", "-b", "main", "--kinetic"]);
        fs::write(f.repo.join("src/app.txt"), b"v1\n").expect("write app.txt");
        f.run_ok(&["add", "src/app.txt"]);
        f.run_ok(&["commit", "-q", "-m", "initial commit"]);
        f
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(arks_bin())
            .current_dir(&self.repo)
            .env("ARKS_PERSONALITY", "arks")
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .args(args)
            .output()
            .expect("run arks")
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "arks {:?} failed ({:?}): stdout={} stderr={}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn spawn_mcp(&self, allow_write: bool) -> McpClient {
        let mut args = vec!["mcp", "serve", "--stdio", "--repo"];
        let repo_str = self.repo.to_str().unwrap();
        args.push(repo_str);
        if allow_write {
            args.push("--allow-write");
        } else {
            args.push("--read-only");
        }
        let mut child = Command::new(arks_bin())
            .env("ARKS_PERSONALITY", "arks")
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn arks mcp serve");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut client = McpClient {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let init = client.rpc("initialize", Some(json!({})));
        assert!(init["result"]["serverInfo"]["name"] == "arks-mcp");
        client
    }
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl McpClient {
    fn rpc(&mut self, method: &str, params: Option<Value>) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let mut req = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(p) = params {
            req["params"] = p;
        }
        let line = serde_json::to_string(&req).unwrap();
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        let mut resp_line = String::new();
        assert!(
            self.stdout.read_line(&mut resp_line).unwrap() > 0,
            "unexpected EOF waiting for MCP response"
        );
        serde_json::from_str(&resp_line).unwrap_or_else(|e| panic!("bad json `{resp_line}`: {e}"))
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.rpc(
            "tools/call",
            Some(json!({ "name": name, "arguments": arguments })),
        )
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_policy(repo: &Path, body: &str) {
    let dir = repo.join(".arks");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("policy.toml"), body.as_bytes()).unwrap();
}

#[test]
fn mcp_enforces_repo_policy_and_exposes_policy_show() {
    let fx = McpFixture::new();
    write_policy(
        &fx.repo,
        r#"
[trunk]
branch = "main"

[refs]
protected = ["main"]

[kinetic]
draft_in_main_checkout = "deny"

[override]
enabled = false
"#,
    );

    let mut mcp = fx.spawn_mcp(true);

    let pol = mcp.call("arks_policy_show", json!({}));
    assert_eq!(pol["result"]["isError"], false, "policy_show={pol}");
    let sc = &pol["result"]["structuredContent"];
    assert_eq!(sc["found"], true);
    assert_eq!(sc["refs"]["protected"], json!(["main"]));
    assert_eq!(sc["kinetic"]["draft_in_main_checkout"], "deny");

    // 1. `arks_draft` on main checkout must fail closed with `-32001` & `policy_denied`.
    let denied_draft = mcp.call("arks_draft", json!({ "message": "blocked draft" }));
    assert_eq!(denied_draft["error"]["code"], -32001, "{denied_draft}");
    assert_eq!(
        denied_draft["error"]["data"]["code"], "policy_denied",
        "{denied_draft}"
    );

    // 2. Spawning a sandbox works, but promoting directly onto protected `main` is denied!
    let sp = mcp.call("arks_sandbox_spawn", json!({ "name": "sbx-prot" }));
    assert_eq!(sp["result"]["isError"], false, "{sp}");
    let denied_promote = mcp.call(
        "arks_sandbox_promote",
        json!({ "name": "sbx-prot", "onto": "main" }),
    );
    assert_eq!(denied_promote["error"]["code"], -32001, "{denied_promote}");
    assert_eq!(
        denied_promote["error"]["data"]["code"], "policy_denied",
        "{denied_promote}"
    );
}

#[test]
fn mcp_enforces_require_lease_and_supports_lease_list_and_renew() {
    let fx = McpFixture::new();
    write_policy(
        &fx.repo,
        r#"
[kinetic]
require_lease = true

[override]
enabled = false
"#,
    );
    fx.run_ok(&["add", ".arks/policy.toml"]);
    fx.run_ok(&["commit", "-q", "-m", "add require_lease policy"]);
    fs::write(fx.repo.join("src/app.txt"), b"v2 edited unleased\n").unwrap();

    let mut mcp = fx.spawn_mcp(true);

    // 1. Without an active lease, `arks_draft` on dirty `src/app.txt` fails with `lease_held`.
    let unleased = mcp.call(
        "arks_draft",
        json!({ "message": "unleased", "actor": "agent-alpha" }),
    );
    assert_eq!(unleased["error"]["code"], -32001, "{unleased}");
    assert_eq!(
        unleased["error"]["data"]["code"], "lease_held",
        "{unleased}"
    );

    // 2. Acquire lease -> list -> renew TTL.
    let acq = mcp.call(
        "arks_lease_acquire",
        json!({ "path": "src/app.txt", "holder": "agent-alpha", "ttl_secs": 30 }),
    );
    assert_eq!(acq["result"]["isError"], false, "{acq}");
    let orig_exp = acq["result"]["structuredContent"]["expires_at_ms"]
        .as_u64()
        .unwrap();

    let listed = mcp.call("arks_lease_list", json!({ "holder": "agent-alpha" }));
    assert_eq!(
        listed["result"]["structuredContent"]["count"], 1,
        "{listed}"
    );
    let empty_other = mcp.call("arks_lease_list", json!({ "holder": "nobody" }));
    assert_eq!(empty_other["result"]["structuredContent"]["count"], 0);

    let renewed = mcp.call(
        "arks_lease_renew",
        json!({ "path": "src/app.txt", "holder": "agent-alpha", "ttl_secs": 300 }),
    );
    assert_eq!(renewed["result"]["isError"], false, "{renewed}");
    let new_exp = renewed["result"]["structuredContent"]["expires_at_ms"]
        .as_u64()
        .unwrap();
    assert!(new_exp > orig_exp, "renewed expiry must extend TTL");

    // 3. Different holder `agent-beta` is blocked while `agent-alpha` owns the lease.
    let stolen = mcp.call(
        "arks_draft",
        json!({ "message": "steal", "actor": "agent-beta" }),
    );
    assert_eq!(stolen["error"]["code"], -32001, "{stolen}");
    assert_eq!(stolen["error"]["data"]["code"], "lease_held", "{stolen}");

    // 4. Owning holder `agent-alpha` succeeds for both `arks_draft` and `arks_amend`.
    let draft_ok = mcp.call(
        "arks_draft",
        json!({ "message": "leased draft", "actor": "agent-alpha" }),
    );
    assert_eq!(draft_ok["result"]["isError"], false, "{draft_ok}");
    let amend_ok = mcp.call(
        "arks_amend",
        json!({ "message": "leased amend", "actor": "agent-alpha" }),
    );
    assert_eq!(amend_ok["result"]["isError"], false, "{amend_ok}");
}

#[test]
fn mcp_sandbox_write_list_discard_op_log_undo_and_error_codes() {
    let fx = McpFixture::new();
    let mut mcp = fx.spawn_mcp(true);

    let sp1 = mcp.call("arks_sandbox_spawn", json!({ "name": "sbx-mcp-1" }));
    assert_eq!(sp1["result"]["isError"], false, "{sp1}");
    let sp2 = mcp.call("arks_sandbox_spawn", json!({ "name": "sbx-mcp-2" }));
    assert_eq!(sp2["result"]["isError"], false, "{sp2}");

    let list1 = mcp.call("arks_sandbox_list", json!({}));
    assert_eq!(list1["result"]["structuredContent"]["count"], 2, "{list1}");

    let disc2 = mcp.call("arks_sandbox_discard", json!({ "name": "sbx-mcp-2" }));
    assert_eq!(disc2["result"]["isError"], false, "{disc2}");

    let list2 = mcp.call("arks_sandbox_list", json!({}));
    assert_eq!(list2["result"]["structuredContent"]["count"], 1, "{list2}");

    let wr = mcp.call(
        "arks_sandbox_write",
        json!({ "name": "sbx-mcp-1", "path": "src/from_mcp.txt", "content": "mcp payload\n" }),
    );
    assert_eq!(wr["result"]["isError"], false, "{wr}");

    let prom = mcp.call("arks_sandbox_promote", json!({ "name": "sbx-mcp-1" }));
    assert_eq!(prom["result"]["isError"], false, "{prom}");
    assert!(fx.repo.join("src/from_mcp.txt").exists());

    let ops = mcp.call("arks_op_log", json!({ "limit": 10 }));
    assert_eq!(ops["result"]["isError"], false, "{ops}");
    assert!(
        ops["result"]["structuredContent"]["count"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );

    let undone = mcp.call("arks_undo", json!({ "steps": 1 }));
    assert_eq!(undone["result"]["isError"], false, "{undone}");
    assert!(!fx.repo.join("src/from_mcp.txt").exists());

    // Machine-readable `error_code` on missing resource exec errors.
    let missing = mcp.call("arks_sandbox_discard", json!({ "name": "does-not-exist" }));
    assert_eq!(missing["result"]["isError"], true, "{missing}");
    assert_eq!(
        missing["result"]["structuredContent"]["error_code"], "not_found",
        "{missing}"
    );
}

#[test]
fn cli_effects_parity_for_sandbox_eval_lease_renew_and_mcp_serve() {
    let fx = McpFixture::new();

    let eval_fx: Value = serde_json::from_str(&fx.run_ok(&[
        "explain-effects",
        "--json",
        "--",
        "sandbox",
        "eval",
        "sbx-00",
        "--",
        "true",
    ]))
    .unwrap();
    assert_eq!(eval_fx["read_only"], false, "{eval_fx}");
    assert!(
        eval_fx["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "sidecar")
    );

    let renew_fx: Value = serde_json::from_str(&fx.run_ok(&[
        "explain-effects",
        "--json",
        "--",
        "lease",
        "renew",
        "--path",
        "src",
    ]))
    .unwrap();
    assert_eq!(renew_fx["read_only"], false, "{renew_fx}");
    assert!(
        renew_fx["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "sidecar")
    );

    let mcp_ro: Value = serde_json::from_str(&fx.run_ok(&[
        "explain-effects",
        "--json",
        "--",
        "mcp",
        "serve",
        "--read-only",
    ]))
    .unwrap();
    assert_eq!(mcp_ro["read_only"], true, "{mcp_ro}");

    let mcp_rw: Value = serde_json::from_str(&fx.run_ok(&[
        "explain-effects",
        "--json",
        "--",
        "mcp",
        "serve",
        "--allow-write",
    ]))
    .unwrap();
    assert_eq!(mcp_rw["read_only"], false, "{mcp_rw}");
    assert!(
        mcp_rw["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "sidecar")
    );
}
