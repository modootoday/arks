//! End-to-end CLI tests for `arks lane retire` (#904).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.9.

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
        .env("ARKS_ACTOR", "lane-tester");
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

fn lane(root: &Path, name: &str) -> serde_json::Value {
    let all: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["lane", "list", "--json"], &[]),
        "lane list",
    ))
    .unwrap();
    all.as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("lane {name} missing"))
}

/// File content with line endings normalized (host `core.autocrlf` may apply on checkout).
fn read_lf(path: &Path) -> String {
    fs::read_to_string(path).unwrap().replace('\r', "")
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
/// lane commit appending `a2`.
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

fn integrate_lane(root: &Path, mode: &str) -> serde_json::Value {
    let head = lane(root, "la")["head_commit_oid"]
        .as_str()
        .unwrap()
        .to_string();
    serde_json::from_str(&assert_ok(
        &run_arks(
            root,
            &[
                "swarm",
                "integrate",
                &head,
                "--onto",
                "main",
                mode,
                "--json",
            ],
            &[],
        ),
        "swarm integrate",
    ))
    .unwrap()
}

fn retire(root: &Path, name: &str) -> Output {
    run_arks(root, &["lane", "retire", name, "--json"], &[])
}

/// Stderr plus stdout: with `--json` refusals are reported on stdout.
fn stderr(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    )
}

fn lane_names(root: &Path) -> Vec<String> {
    let all: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["lane", "list", "--json"], &[]),
        "lane list",
    ))
    .unwrap();
    all.as_array()
        .unwrap()
        .iter()
        .map(|l| l["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn retire_after_linear_integrate_removes_lane_by_ancestry() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    integrate_lane(&root, "--linear");

    let out: serde_json::Value =
        serde_json::from_str(&assert_ok(&retire(&root, "la"), "lane retire")).unwrap();
    assert_eq!(out["ok"], true);
    assert_eq!(out["retired"], "la");
    assert_eq!(out["landed_by"], "ancestry");
    assert!(lane_names(&root).is_empty());
    let refs = assert_ok(
        &run_arks(&root, &["for-each-ref", "refs/arks/lanes/"], GIT),
        "for-each-ref",
    );
    assert!(refs.trim().is_empty(), "lane ref left behind: {refs}");
    assert_eq!(read_lf(&root.join("pkg-a/x")), body(40, &["a2"]));
}

#[test]
fn retire_after_squash_integrate_removes_lane() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    integrate_lane(&root, "--squash");

    let out: serde_json::Value =
        serde_json::from_str(&assert_ok(&retire(&root, "la"), "lane retire")).unwrap();
    assert_eq!(out["retired"], "la");
    assert!(lane_names(&root).is_empty());
    assert_eq!(read_lf(&root.join("pkg-a/x")), body(40, &["a2"]));
}

#[test]
fn retire_detects_hand_made_squash_by_content() {
    let (_dir, root, init) = repo_with_one_lane_commit();
    let one = lane(&root, "la")["head_commit_oid"]
        .as_str()
        .unwrap()
        .to_string();

    // Land the same content as a brand-new commit (what an upstream squash merge does).
    assert_ok(
        &run_arks(&root, &["reset", "--mixed", &init], GIT),
        "back to init",
    );
    assert_ok(&run_arks(&root, &["add", "pkg-a/x"], GIT), "add");
    assert_ok(
        &run_arks(&root, &["commit", "-m", "squash of la"], GIT),
        "squash commit",
    );
    assert_ne!(rev(&root, "HEAD"), one);

    let out: serde_json::Value =
        serde_json::from_str(&assert_ok(&retire(&root, "la"), "lane retire")).unwrap();
    assert_eq!(out["landed_by"], "content");
    assert!(lane_names(&root).is_empty());
}

#[test]
fn retire_refuses_lane_that_has_not_landed() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    let out = retire(&root, "la");
    assert!(!out.status.success(), "retire must be refused");
    assert!(
        stderr(&out).contains("have not landed"),
        "unexpected refusal: {}",
        stderr(&out)
    );
    assert_eq!(lane_names(&root), vec!["la".to_string()]);
}

#[test]
fn retire_refuses_lane_with_pending_owned_changes() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    integrate_lane(&root, "--linear");
    fs::write(root.join("pkg-a/x"), body(40, &["a2", "a3"])).unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "assign", "pkg-a/x", "--lane", "la"], &[]),
        "assign",
    );
    let out = retire(&root, "la");
    assert!(!out.status.success(), "retire must be refused");
    assert!(
        stderr(&out).contains("still owns uncommitted edits"),
        "unexpected refusal: {}",
        stderr(&out)
    );
    assert_eq!(lane_names(&root), vec!["la".to_string()]);
    assert_eq!(read_lf(&root.join("pkg-a/x")), body(40, &["a2", "a3"]));
}

#[test]
fn retire_can_be_undone() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    integrate_lane(&root, "--linear");
    let before = lane(&root, "la");
    assert_ok(&retire(&root, "la"), "lane retire");
    assert!(lane_names(&root).is_empty());

    assert_ok(&run_arks(&root, &["undo", "--json"], &[]), "undo retire");
    assert_eq!(lane(&root, "la"), before);
    let lane_ref = rev(&root, "refs/arks/lanes/la");
    assert_eq!(lane_ref, before["head_commit_oid"].as_str().unwrap());
}

#[test]
fn delete_force_on_landed_lane_points_at_retire() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    integrate_lane(&root, "--linear");
    let out = run_arks(&root, &["lane", "delete", "la", "--force"], &[]);
    assert_ok(&out, "lane delete --force");
    assert!(
        stderr(&out).contains("had already landed") && stderr(&out).contains("arks lane retire la"),
        "missing notice: {}",
        stderr(&out)
    );
}

#[test]
fn delete_force_on_unlanded_lane_has_no_notice() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    let out = run_arks(&root, &["lane", "delete", "la", "--force"], &[]);
    assert_ok(&out, "lane delete --force");
    assert!(
        !stderr(&out).contains("had already landed"),
        "unexpected notice: {}",
        stderr(&out)
    );
}
