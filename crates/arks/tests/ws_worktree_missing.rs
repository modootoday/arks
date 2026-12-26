//! End-to-end CLI tests for a workspace whose linked worktree was removed behind
//! arks (#951): `ws list` marks the entry and `ws spawn` names the stale entry.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.3 item 4.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Ws Tester")
        .env("GIT_AUTHOR_EMAIL", "ws@example.com")
        .env("GIT_COMMITTER_NAME", "Ws Tester")
        .env("GIT_COMMITTER_EMAIL", "ws@example.com")
        .env("ARKS_ACTOR", "ws-tester")
        .env("ARKS_PERSONALITY", "arks")
        .output()
        .expect("spawn arks")
}

fn assert_ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stock_git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Repo with one commit, Kinetic enabled, and a `--cow` workspace `w1`.
/// Returns the temp dir guard, the main worktree, and the workspace directory.
fn repo_with_cow_workspace() -> (TempDir, PathBuf, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    assert_ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
    assert_ok(&run_arks(&root, &["add", "-A"]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    assert_ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
    let spawned: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["ws", "spawn", "w1", "--cow", "--json"]),
        "ws spawn",
    ))
    .unwrap();
    let wt = PathBuf::from(
        spawned["git_worktree_path"]
            .as_str()
            .expect("worktree path"),
    );
    assert!(wt.join(".git").is_file(), "spawned worktree has a gitfile");
    (dir, root, wt)
}

/// Remove the linked worktree the way stock `git worktree remove --force` does:
/// the working directory and `$GIT_COMMON_DIR/worktrees/arks-<id>` both go away,
/// the arks workspace record stays.
fn remove_worktree_behind_arks(root: &Path, wt: &Path) {
    if stock_git_available() {
        let out = Command::new("git")
            .args(["worktree", "remove", "--force"])
            .arg(wt)
            .current_dir(root)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "maintenance.auto")
            .env("GIT_CONFIG_VALUE_0", "false")
            .output()
            .expect("spawn git");
        assert_ok(&out, "git worktree remove");
    } else {
        fs::remove_dir_all(wt).unwrap();
        fs::remove_dir_all(root.join(".git/worktrees/arks-w1")).unwrap();
    }
    assert!(!wt.exists(), "worktree directory is gone");
}

fn list_json(root: &Path) -> serde_json::Value {
    serde_json::from_str(&assert_ok(
        &run_arks(root, &["ws", "list", "--json"]),
        "ws list --json",
    ))
    .unwrap()
}

#[test]
fn live_workspace_has_no_missing_marker() {
    let (_dir, root, _wt) = repo_with_cow_workspace();

    let text = assert_ok(&run_arks(&root, &["ws", "list"]), "ws list");
    assert!(text.contains("colocated=true"), "{text}");
    assert!(!text.contains("worktree missing"), "{text}");

    let entry = &list_json(&root)[0];
    assert_eq!(entry["workspace_id"], "w1");
    assert_eq!(entry["colocated"], true);
    assert!(
        entry.get("worktree_missing").is_none(),
        "field is absent on a live workspace: {entry}"
    );
}

#[test]
fn in_memory_workspace_has_no_missing_marker() {
    let (_dir, root, _wt) = repo_with_cow_workspace();
    assert_ok(
        &run_arks(&root, &["ws", "spawn", "mem", "--in-memory"]),
        "ws spawn --in-memory",
    );

    let text = assert_ok(&run_arks(&root, &["ws", "list"]), "ws list");
    let mem_line = text
        .lines()
        .find(|l| l.starts_with("mem\t"))
        .unwrap_or_else(|| panic!("mem missing from: {text}"));
    assert!(mem_line.ends_with("colocated=false"), "{mem_line}");
}

#[test]
fn removed_worktree_is_marked_in_ws_list() {
    let (_dir, root, wt) = repo_with_cow_workspace();
    remove_worktree_behind_arks(&root, &wt);

    let text = assert_ok(&run_arks(&root, &["ws", "list"]), "ws list");
    let line = text
        .lines()
        .find(|l| l.starts_with("w1\t"))
        .unwrap_or_else(|| panic!("w1 must stay listed: {text}"));
    let fields: Vec<&str> = line.split('\t').collect();
    assert_eq!(fields[4], "colocated=false", "{line}");
    assert_eq!(fields.get(5), Some(&"[worktree missing]"), "{line}");

    let entry = &list_json(&root)[0];
    assert_eq!(entry["workspace_id"], "w1");
    assert_eq!(entry["colocated"], false);
    assert_eq!(entry["worktree_missing"], true, "{entry}");
}

#[test]
fn spawn_over_stale_entry_names_the_clearing_command() {
    let (_dir, root, wt) = repo_with_cow_workspace();
    remove_worktree_behind_arks(&root, &wt);

    let out = run_arks(&root, &["ws", "spawn", "w1", "--cow"]);
    assert!(!out.status.success(), "spawn over a stale entry is refused");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("stale"), "{err}");
    assert!(err.contains("worktree is missing"), "{err}");
    assert!(err.contains("arks ws remove w1"), "{err}");

    // The refusal does not delete the entry.
    assert_eq!(list_json(&root)[0]["worktree_missing"], true);

    // The named command clears it, and the id is usable again.
    assert_ok(&run_arks(&root, &["ws", "remove", "w1"]), "ws remove");
    assert_eq!(list_json(&root).as_array().unwrap().len(), 0);
    assert_ok(&run_arks(&root, &["ws", "spawn", "w1", "--cow"]), "respawn");
    let entry = &list_json(&root)[0];
    assert_eq!(entry["colocated"], true);
    assert!(entry.get("worktree_missing").is_none(), "{entry}");
}

#[test]
fn spawn_over_live_workspace_keeps_the_plain_refusal() {
    let (_dir, root, _wt) = repo_with_cow_workspace();

    let out = run_arks(&root, &["ws", "spawn", "w1", "--cow"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("already exists"), "{err}");
    assert!(!err.contains("stale"), "{err}");
}
