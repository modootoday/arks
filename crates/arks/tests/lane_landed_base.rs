//! End-to-end CLI tests for lane base advancement onto landed commits and the
//! checkout-behind guard (#899, #902).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.8.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::SystemTime;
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

fn integrate_lane(root: &Path) -> serde_json::Value {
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
                "--linear",
                "--json",
            ],
            &[],
        ),
        "swarm integrate",
    ))
    .unwrap()
}

#[test]
fn issue_899_lane_keeps_committing_after_its_commit_was_integrated() {
    let (_dir, root, _init) = repo_with_one_lane_commit();

    let integrated = integrate_lane(&root);
    assert_eq!(integrated["repointed_lanes"], serde_json::json!(["la"]));
    let main1 = rev(&root, "main");
    let la = lane(&root, "la");
    assert_eq!(la["head_commit_oid"], main1.as_str());
    assert_eq!(la["base_commit_oid"], main1.as_str());
    assert_eq!(la["base_landed"], true);

    // A further edit to the same file commits as a child of what landed.
    fs::write(root.join("pkg-a/x"), body(40, &["a2", "a3"])).unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "two"], &[]),
        "second lane commit after integrate",
    );
    let la = lane(&root, "la");
    let two = la["head_commit_oid"].as_str().unwrap().to_string();
    assert_eq!(rev(&root, &format!("{two}^")), main1);
    assert_eq!(read_lf(&root.join("pkg-a/x")), body(40, &["a2", "a3"]));

    // Integrating again lands exactly one more commit.
    integrate_lane(&root);
    let log = assert_ok(
        &run_arks(&root, &["log", "--format=%s", "main"], GIT),
        "log",
    );
    assert_eq!(log.lines().collect::<Vec<_>>(), vec!["two", "one", "init"]);
    let clean = assert_ok(&run_arks(&root, &["status", "--porcelain"], GIT), "status");
    assert!(clean.trim().is_empty(), "unexpected status: {clean}");
}

#[test]
fn issue_899_lane_fast_forwarded_by_stock_git_keeps_committing() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    let one = lane(&root, "la")["head_commit_oid"]
        .as_str()
        .unwrap()
        .to_string();

    // The lane commit reaches the checkout without `swarm integrate`.
    // (`merge --ff-only` refuses here because the applied lane already projects the
    // same content into the working tree, so move the branch and index only.)
    assert_ok(
        &run_arks(&root, &["reset", "--mixed", &one], GIT),
        "stock branch move",
    );
    assert_eq!(rev(&root, "HEAD"), one);

    fs::write(root.join("pkg-a/x"), body(40, &["a2", "a3"])).unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "two"], &[]),
        "lane commit after stock ff",
    );
    let la = lane(&root, "la");
    assert_eq!(la["base_commit_oid"], one.as_str());
    assert_eq!(la["base_landed"], true);
    let two = la["head_commit_oid"].as_str().unwrap().to_string();
    assert_eq!(rev(&root, &format!("{two}^")), one);
}

#[test]
fn issue_902_reset_behind_lane_refuses_commit_instead_of_reverting() {
    let (_dir, root, init) = repo_with_one_lane_commit();
    integrate_lane(&root);
    let main1 = rev(&root, "main");

    // A stock reset moves the checkout back behind the lane's landed commit.
    assert_ok(
        &run_arks(&root, &["reset", "--hard", &init], GIT),
        "stock reset",
    );
    assert_eq!(read_lf(&root.join("pkg-a/x")), body(40, &[]));

    // Status names the condition and attributes nothing to the lane.
    let status: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "la", "--json"], &[]),
        "lane status",
    ))
    .unwrap();
    let entry = &status["lanes"][0];
    assert_eq!(entry["pending_hunks"], 0, "status: {status}");
    assert_eq!(entry["pending_files"], 0, "status: {status}");
    assert!(
        entry["warnings"]
            .as_array()
            .is_some_and(|w| w.iter().any(|m| m
                .as_str()
                .unwrap_or("")
                .contains("checkout moved behind lane `la`"))),
        "expected checkout-behind warning: {status}"
    );

    // Commit refuses, creates nothing, and leaves the lane where it landed.
    let refused = run_arks(&root, &["lane", "commit", "la", "-m", "after-reset"], &[]);
    assert!(!refused.status.success(), "commit must be refused");
    let err = String::from_utf8_lossy(&refused.stderr);
    assert!(
        err.contains("checkout moved behind lane `la`") && err.contains(&main1[..8]),
        "unexpected refusal: {err}"
    );
    assert_eq!(lane(&root, "la")["head_commit_oid"], main1.as_str());
    assert_eq!(read_lf(&root.join("pkg-a/x")), body(40, &[]));

    // Moving the checkout forward again makes the lane usable.
    assert_ok(
        &run_arks(&root, &["reset", "--hard", &main1], GIT),
        "move forward",
    );
    fs::write(root.join("pkg-a/x"), body(40, &["a2", "a3"])).unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "two"], &[]),
        "lane commit after moving forward",
    );
    let two = lane(&root, "la")["head_commit_oid"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(rev(&root, &format!("{two}^")), main1);
}

#[test]
fn integrate_delete_lane_removes_a_lane_it_re_pointed() {
    let (_dir, root, _init) = repo_with_one_lane_commit();
    let head = lane(&root, "la")["head_commit_oid"]
        .as_str()
        .unwrap()
        .to_string();
    // Let the clock move on so the replayed commit gets a new object ID and the
    // lane is re-pointed onto it before `--delete-lane` looks at it. A clock that
    // is set back can make a wait of fixed length too short.
    let args = ["log", "-1", "--format=%ct", &head];
    let committed = assert_ok(&run_arks(&root, &args, GIT), "log");
    let committed: u64 = committed.trim().parse().unwrap();
    let now = || SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    while now().unwrap().as_secs() <= committed {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &head,
                "--onto",
                "main",
                "--linear",
                "--delete-lane",
                "--json",
            ],
            &[],
        ),
        "swarm integrate --delete-lane",
    ))
    .unwrap();
    assert_ne!(rev(&root, "main"), head, "replay must produce a new commit");
    assert_eq!(out["deleted_lanes"], serde_json::json!(["la"]), "{out}");
    let lanes = assert_ok(&run_arks(&root, &["lane", "list", "--json"], &[]), "list");
    assert_eq!(lanes.trim(), "[]");
}
