//! End-to-end CLI tests for `arks undo`: it lists what it reversed, refuses to
//! reverse a change made with Git outside arks unless asked (#976), and says
//! that a spawned workspace is still there (#977).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Safe undo).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str], personality: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Undo Tester")
        .env("GIT_AUTHOR_EMAIL", "undo@example.com")
        .env("GIT_COMMITTER_NAME", "Undo Tester")
        .env("GIT_COMMITTER_EMAIL", "undo@example.com")
        .env("ARKS_ACTOR", "undo-tester")
        .env("ARKS_PERSONALITY", personality);
    command
}

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    arks(cwd, args, personality).output().expect("spawn arks")
}

fn ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn kinetic_repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(&root).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"], "arks"), "init");
    fs::write(root.join("a"), "a\n").unwrap();
    ok(&run_arks(&root, &["add", "a"], "arks"), "add");
    ok(
        &run_arks(&root, &["commit", "-m", "init"], "arks"),
        "commit",
    );
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    (dir, root)
}

fn commit_file(root: &Path, name: &str, message: &str, personality: &str) {
    fs::write(root.join(name), format!("{name}\n")).unwrap();
    ok(&run_arks(root, &["add", name], personality), "add");
    ok(
        &run_arks(root, &["commit", "-m", message], personality),
        "commit",
    );
}

fn subjects(root: &Path) -> Vec<String> {
    ok(&run_arks(root, &["log", "--format=%s"], "arks"), "log")
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn undo_refuses_a_change_made_with_git_outside_arks() {
    let (_dir, root) = kinetic_repo();
    // The `git` personality stands in for a stock Git client: nothing tells the
    // journal who moved the branch.
    commit_file(&root, "h.txt", "human", "git");

    let refused = run_arks(&root, &["undo"], "arks");
    assert!(!refused.status.success(), "undo must refuse");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("external git import"), "{stderr}");
    assert!(stderr.contains("--include-external"), "{stderr}");
    assert_eq!(subjects(&root), ["human", "init"]);
    assert!(root.join("h.txt").is_file());

    let out = ok(
        &run_arks(&root, &["undo", "--include-external"], "arks"),
        "undo --include-external",
    );
    assert!(out.contains("Undid 1 operation(s)"), "{out}");
    assert!(out.contains("undone: "), "{out}");
    assert!(out.contains("external git import"), "{out}");
    assert_eq!(subjects(&root), ["init"]);
}

#[test]
fn arks_commit_is_its_own_operation_and_undoes_without_a_flag() {
    let (_dir, root) = kinetic_repo();
    commit_file(&root, "k.txt", "arks commit", "arks");

    let log = ok(
        &run_arks(&root, &["op", "log", "-n", "1"], "arks"),
        "op log",
    );
    assert!(log.contains("arks commit ("), "{log}");
    assert!(!log.contains("external git import"), "{log}");

    let out = ok(&run_arks(&root, &["undo"], "arks"), "undo");
    assert!(out.contains("undone: "), "{out}");
    assert!(out.contains("arks commit ("), "{out}");
    assert_eq!(subjects(&root), ["init"]);

    ok(&run_arks(&root, &["redo"], "arks"), "redo");
    assert_eq!(subjects(&root), ["arks commit", "init"]);
}

#[test]
fn a_pending_external_change_is_not_credited_to_the_next_arks_verb() {
    let (_dir, root) = kinetic_repo();
    commit_file(&root, "h.txt", "human", "git");
    commit_file(&root, "k.txt", "arks commit", "arks");

    let log = ok(
        &run_arks(&root, &["op", "log", "-n", "2"], "arks"),
        "op log",
    );
    let lines: Vec<&str> = log.lines().collect();
    assert!(lines[0].contains("arks commit ("), "{log}");
    assert!(lines[1].contains("external git import"), "{log}");

    let json = ok(&run_arks(&root, &["undo", "--json"], "arks"), "undo --json");
    let v: serde_json::Value = serde_json::from_str(&json).expect("undo json");
    assert_eq!(v["undone"].as_array().map(Vec::len), Some(1), "{json}");
    assert_eq!(subjects(&root), ["human", "init"]);
}

#[test]
fn undo_after_ws_spawn_says_the_workspace_is_still_there() {
    let (_dir, root) = kinetic_repo();
    ok(
        &run_arks(&root, &["ws", "spawn", "w1", "--cow"], "arks"),
        "ws spawn",
    );

    let out = ok(&run_arks(&root, &["undo"], "arks"), "undo");
    assert!(out.contains("undone: "), "{out}");
    assert!(out.contains("workspace `w1` was not removed"), "{out}");
    assert!(out.contains("arks ws remove w1"), "{out}");

    let list = ok(&run_arks(&root, &["ws", "list"], "arks"), "ws list");
    assert!(list.contains("w1"), "{list}");
}

/// Each one looks at the index before another one writes it.
#[test]
fn op_restore_at_the_same_time_leaves_no_failure() {
    let (_dir, root) = kinetic_repo();
    let log = ok(&run_arks(&root, &["op", "log", "--json"], "arks"), "op log");
    let log: serde_json::Value = serde_json::from_str(&log).unwrap();
    let first = log.as_array().unwrap()[0]["op_id"].as_str().unwrap();
    for round in 0..3 {
        for name in ["b", "c"] {
            fs::write(root.join(name), format!("{round}\n")).unwrap();
            ok(&run_arks(&root, &["draft", "-m", name], "arks"), "draft");
        }
        let children: Vec<_> = (0..4)
            .map(|_| {
                arks(&root, &["op", "restore", first], "arks")
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in children {
            ok(&child.wait_with_output().unwrap(), "op restore");
        }
        let status = ok(
            &run_arks(&root, &["status", "--porcelain"], "git"),
            "status",
        );
        assert_eq!(status, "", "round {round}");
    }
}
