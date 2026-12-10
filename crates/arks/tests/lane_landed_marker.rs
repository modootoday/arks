//! End-to-end CLI tests for the landed marker in `arks lane status` and `arks sl` (#929).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.9 item 6.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Lane Tester")
        .env("GIT_AUTHOR_EMAIL", "lane@example.com")
        .env("GIT_COMMITTER_NAME", "Lane Tester")
        .env("GIT_COMMITTER_EMAIL", "lane@example.com")
        .env("ARKS_ACTOR", "lane-tester")
        .env_remove("ARKS_LANE");
    if !envs.iter().any(|(k, _)| *k == "ARKS_PERSONALITY") {
        cmd.env("ARKS_PERSONALITY", "arks");
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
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

const GIT: &[(&str, &str)] = &[("ARKS_PERSONALITY", "git")];

fn rev(root: &Path, rev: &str) -> String {
    assert_ok(&run_arks(root, &["rev-parse", rev], GIT), "rev-parse")
        .trim()
        .to_string()
}

fn json(root: &Path, args: &[&str]) -> serde_json::Value {
    serde_json::from_str(&assert_ok(&run_arks(root, args, &[]), &args.join(" "))).unwrap()
}

fn body(lines: usize, extra: &[&str]) -> String {
    let mut s: String = (1..=lines).map(|n| format!("{n}\n")).collect();
    for e in extra {
        s.push_str(e);
        s.push('\n');
    }
    s
}

/// Repo with one 40-line file, Kinetic enabled, lane `la` leased on `pkg-a`, and one
/// lane commit appending `a2`. Returns the initial commit.
fn repo_with_one_lane_commit() -> (TempDir, std::path::PathBuf, String) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    assert_ok(&run_arks(&root, &["init", "-b", "main"], &[]), "init");
    fs::write(root.join("pkg-a/x"), body(40, &[])).unwrap();
    assert_ok(&run_arks(&root, &["add", "-A"], &[]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "init"], &[]), "commit");
    let init = rev(&root, "HEAD");
    assert_ok(&run_arks(&root, &["kinetic", "enable"], &[]), "enable");
    assert_ok(&run_arks(&root, &["lane", "create", "la"], &[]), "lane la");
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease",
    );
    fs::write(root.join("pkg-a/x"), body(40, &["a2"])).unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "one"], &[]),
        "lane commit one",
    );
    (dir, root, init)
}

fn lane_head(root: &Path) -> String {
    json(root, &["lane", "list", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "la")
        .expect("lane la")["head_commit_oid"]
        .as_str()
        .unwrap()
        .to_string()
}

fn integrate_linear(root: &Path) {
    let head = lane_head(root);
    assert_ok(
        &run_arks(
            root,
            &[
                "swarm",
                "integrate",
                &head,
                "--onto",
                "main",
                "--linear",
                "--json",
            ],
            &[],
        ),
        "swarm integrate",
    );
}

/// Land the lane's content as a brand-new commit (what an upstream squash merge does).
fn squash_by_hand(root: &Path, init: &str) {
    assert_ok(
        &run_arks(root, &["reset", "--mixed", init], GIT),
        "back to init",
    );
    assert_ok(&run_arks(root, &["add", "pkg-a/x"], GIT), "add");
    assert_ok(
        &run_arks(root, &["commit", "-m", "squash of la"], GIT),
        "squash commit",
    );
}

/// The `la` entry of `arks lane status --all --json`.
fn status_entry(root: &Path) -> serde_json::Value {
    json(root, &["lane", "status", "--all", "--json"])["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["lane"]["name"] == "la")
        .cloned()
        .expect("status entry for la")
}

fn status_text(root: &Path) -> String {
    assert_ok(
        &run_arks(root, &["lane", "status", "--all"], &[]),
        "lane status",
    )
}

/// The `la` lane object of `arks sl --json`, wherever it is rendered.
fn sl_lane(root: &Path) -> serde_json::Value {
    json(root, &["sl", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row["lanes"].as_array().cloned().unwrap_or_default())
        .find(|l| l["name"] == "la")
        .expect("sl lane la")
}

fn sl_text(root: &Path) -> String {
    assert_ok(&run_arks(root, &["sl"], &[]), "sl")
}

/// What `arks lane retire la --json` decides, or `None` when it refuses.
fn retire_decision(root: &Path) -> Option<String> {
    let out = run_arks(root, &["lane", "retire", "la", "--json"], &[]);
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    Some(v["landed_by"].as_str().unwrap().to_string())
}

#[test]
fn unlanded_lane_has_no_marker() {
    let (_dir, root, _init) = repo_with_one_lane_commit();

    let entry = status_entry(&root);
    assert!(entry.get("landed").is_none(), "unexpected marker: {entry}");
    let text = status_text(&root);
    assert!(!text.contains("[landed:"), "unexpected marker: {text}");
    assert!(!text.contains("retire with:"), "unexpected hint: {text}");

    let lane = sl_lane(&root);
    assert!(lane.get("landed").is_none(), "unexpected marker: {lane}");
    assert!(
        !sl_text(&root).contains(":landed"),
        "unexpected sl marker: {}",
        sl_text(&root)
    );

    assert_eq!(retire_decision(&root), None, "retire must agree");
}

#[test]
fn lane_landed_by_ancestry_is_marked_and_retire_agrees() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    integrate_linear(&root);

    assert_eq!(sl_lane(&root)["landed"], "ancestry");
    let sl = sl_text(&root);
    assert!(sl.contains("[lane:la:landed:ancestry]"), "sl: {sl}");

    assert_eq!(status_entry(&root)["landed"], "ancestry");
    let text = status_text(&root);
    assert!(text.contains("[landed: ancestry]"), "status: {text}");
    assert!(
        text.contains("retire with: arks lane retire la"),
        "status: {text}"
    );

    assert_eq!(retire_decision(&root).as_deref(), Some("ancestry"));
}

#[test]
fn lane_landed_by_content_is_marked_and_retire_agrees() {
    let (_dir, root, init) = repo_with_one_lane_commit();
    let one = lane_head(&root);
    squash_by_hand(&root, &init);
    assert_ne!(rev(&root, "HEAD"), one);

    assert_eq!(sl_lane(&root)["landed"], "content");
    let sl = sl_text(&root);
    assert!(sl.contains("[lane:la:landed:content]"), "sl: {sl}");

    assert_eq!(status_entry(&root)["landed"], "content");
    let text = status_text(&root);
    assert!(text.contains("[landed: content]"), "status: {text}");
    assert!(
        text.contains("retire with: arks lane retire la"),
        "status: {text}"
    );

    assert_eq!(retire_decision(&root).as_deref(), Some("content"));
}

#[test]
fn landed_lane_with_pending_edits_is_marked_without_retire_hint() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    integrate_linear(&root);
    fs::write(root.join("pkg-a/x"), body(40, &["a2", "a3"])).unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "assign", "pkg-a/x", "--lane", "la"], &[]),
        "assign",
    );

    assert_eq!(status_entry(&root)["landed"], "ancestry");
    let text = status_text(&root);
    assert!(text.contains("[landed: ancestry]"), "status: {text}");
    assert!(!text.contains("retire with:"), "unexpected hint: {text}");
    assert_eq!(retire_decision(&root), None, "pending edits block retire");
}

#[test]
fn lane_without_own_commits_is_not_marked() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(&root).unwrap();
    assert_ok(&run_arks(&root, &["init", "-b", "main"], &[]), "init");
    fs::write(root.join("x"), body(3, &[])).unwrap();
    assert_ok(&run_arks(&root, &["add", "-A"], &[]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "init"], &[]), "commit");
    assert_ok(&run_arks(&root, &["kinetic", "enable"], &[]), "enable");
    assert_ok(&run_arks(&root, &["lane", "create", "la"], &[]), "lane la");

    let entry = status_entry(&root);
    assert!(entry.get("landed").is_none(), "unexpected marker: {entry}");
    assert!(!status_text(&root).contains("[landed:"));
    assert!(sl_lane(&root).get("landed").is_none());
    assert_eq!(retire_decision(&root), None, "retire must agree");
}
