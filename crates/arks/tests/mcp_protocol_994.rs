//! End-to-end tests for `arks mcp serve --stdio` protocol details (#994):
//! `resources/list` carries resources only, and `tools/call` refuses argument
//! names the tool schema does not declare.
//!
//! MCP specification: <https://modelcontextprotocol.io/specification/2024-11-05/server/resources>
//! (`resources/list` returns `resources`; templates come from
//! `resources/templates/list`).

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn arks(cwd: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    c.current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Mcp Tester")
        .env("GIT_AUTHOR_EMAIL", "mcp@example.com")
        .env("GIT_COMMITTER_NAME", "Mcp Tester")
        .env("GIT_COMMITTER_EMAIL", "mcp@example.com");
    c
}

fn run(cwd: &Path, args: &[&str]) {
    let out = arks(cwd).args(args).output().expect("spawn arks");
    assert!(
        out.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"]);
    fs::write(root.join("f"), "1\n").unwrap();
    run(&root, &["add", "f"]);
    run(&root, &["commit", "-m", "init"]);
    run(&root, &["kinetic", "enable"]);
    (dir, root)
}

/// Send the requests to one read-only server; replies in request order.
fn serve(root: &Path, requests: &[Value]) -> Vec<Value> {
    let mut child = arks(root)
        .args(["mcp", "serve", "--stdio", "--read-only"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp server");
    {
        let mut stdin = child.stdin.take().unwrap();
        for r in requests {
            writeln!(stdin, "{r}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("json reply"))
        .collect()
}

fn call(id: u32, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
           "params": {"name": name, "arguments": arguments}})
}

#[test]
fn resources_list_has_no_templates_member() {
    let (_dir, root) = repo();
    let replies = serve(
        &root,
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "resources/list"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "resources/templates/list"}),
        ],
    );
    let list = replies[0]["result"].as_object().expect("resources/list");
    assert!(list["resources"].is_array());
    assert!(!list.contains_key("resourceTemplates"), "{list:?}");
    assert!(
        replies[1]["result"]["resourceTemplates"]
            .as_array()
            .is_some_and(|t| !t.is_empty()),
        "templates stay available from resources/templates/list"
    );
}

#[test]
fn tools_call_refuses_undeclared_arguments() {
    let (_dir, root) = repo();
    let replies = serve(
        &root,
        &[
            call(1, "arks_lane_status", json!({"lanes": "x"})),
            call(2, "arks_status", json!({"bogus": 1})),
            call(3, "arks_status", json!({})),
            call(4, "arks_diff", json!({"context": 1})),
            call(5, "no_such_tool", json!({"x": 1})),
        ],
    );
    for (reply, arg) in [(&replies[0], "lanes"), (&replies[1], "bogus")] {
        assert_eq!(reply["error"]["code"], json!(-32602), "{reply}");
        let msg = reply["error"]["message"].as_str().unwrap();
        assert!(msg.contains(&format!("unknown argument `{arg}`")), "{msg}");
    }
    // Declared arguments and argument-free calls still answer.
    assert_eq!(
        replies[2]["result"]["isError"],
        json!(false),
        "{}",
        replies[2]
    );
    assert_eq!(
        replies[3]["result"]["isError"],
        json!(false),
        "{}",
        replies[3]
    );
    // An unknown tool is reported as such, not as an unknown argument.
    let msg = replies[4]["error"]["message"].as_str().unwrap();
    assert!(msg.contains("unknown tool"), "{msg}");
}
