//! End-to-end CLI tests for committed lane content put back to `HEAD` content by a
//! stock Git command (#950).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.11.

use std::fs;
use std::path::{Path, PathBuf};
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

fn lane_head(root: &Path) -> String {
    assert_ok(
        &run_arks(root, &["rev-parse", "refs/arks/lanes/la"], GIT),
        "rev-parse lane",
    )
    .trim()
    .to_string()
}

fn status_json(root: &Path) -> serde_json::Value {
    let all: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["lane", "status", "la", "--json"], &[]),
        "lane status",
    ))
    .unwrap();
    all["lanes"][0].clone()
}

fn read_lf(path: &Path) -> String {
    fs::read_to_string(path).unwrap().replace('\r', "")
}

fn body(extra: &[&str]) -> String {
    let mut s: String = (1..=30).map(|n| format!("{n}\n")).collect();
    for e in extra {
        s.push_str(e);
        s.push('\n');
    }
    s
}

/// Repo with `pkg-a/x` (30 lines) and `pkg-a/y`, Kinetic enabled, lane `la` leased on
/// `pkg-a`, and one lane commit appending `la-committed` to `pkg-a/x`.
fn repo_with_one_lane_commit() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    assert_ok(&run_arks(&root, &["init", "-b", "main"], &[]), "init");
    fs::write(root.join("pkg-a/x"), body(&[])).unwrap();
    fs::write(root.join("pkg-a/y"), "y\n").unwrap();
    assert_ok(&run_arks(&root, &["add", "-A"], &[]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "init"], &[]), "commit");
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
    fs::write(root.join("pkg-a/x"), body(&["la-committed"])).unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "one"], &[]),
        "lane commit one",
    );
    (dir, root)
}

/// What `git restore <path>` / `git checkout -- <path>` / `git stash` leave behind:
/// the file holds exactly its `HEAD` content.
fn put_back_to_head(root: &Path) {
    fs::write(root.join("pkg-a/x"), body(&[])).unwrap();
}

#[test]
fn lane_commit_refuses_when_committed_content_was_put_back_to_head() {
    let (_dir, root) = repo_with_one_lane_commit();
    let head_before = lane_head(&root);
    put_back_to_head(&root);

    let entry = status_json(&root);
    assert_eq!(entry["reverted_paths"], serde_json::json!(["pkg-a/x"]));
    assert!(
        entry["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("--restore-content")),
        "status warns: {entry}"
    );

    for extra in [&[][..], &["--all"][..], &["--amend"][..]] {
        let mut args = vec!["lane", "commit", "la", "-m", "two"];
        args.extend_from_slice(extra);
        let out = run_arks(&root, &args, &[]);
        assert!(!out.status.success(), "commit {extra:?} must refuse");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("pkg-a/x") && err.contains("arks lane repair la --restore-content"),
            "refusal names the path and the way back: {err}"
        );
        assert_eq!(lane_head(&root), head_before, "no commit for {extra:?}");
    }
}

#[test]
fn repair_restore_content_writes_the_lane_content_back() {
    let (_dir, root) = repo_with_one_lane_commit();
    let head_before = lane_head(&root);
    // An unrelated uncommitted edit must survive the restore.
    fs::write(root.join("pkg-a/y"), "y\nmine\n").unwrap();
    put_back_to_head(&root);

    let plain = assert_ok(
        &run_arks(&root, &["lane", "repair", "la"], &[]),
        "plain repair",
    );
    assert!(
        !plain.contains("restored"),
        "plain repair writes no content"
    );
    assert_eq!(read_lf(&root.join("pkg-a/x")), body(&[]));

    let out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "repair", "la", "--restore-content", "--json"],
            &[],
        ),
        "repair --restore-content",
    ))
    .unwrap();
    assert_eq!(out["restored_content"], serde_json::json!(["pkg-a/x"]));
    assert_eq!(read_lf(&root.join("pkg-a/x")), body(&["la-committed"]));
    assert_eq!(read_lf(&root.join("pkg-a/y")), "y\nmine\n");
    assert_eq!(lane_head(&root), head_before);

    let entry = status_json(&root);
    assert!(entry.get("reverted_paths").is_none(), "cleared: {entry}");

    fs::write(root.join("pkg-a/x"), body(&["la-committed", "two"])).unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "two", "--all"], &[]),
        "lane commit two",
    );
    let stat = assert_ok(
        &run_arks(
            &root,
            &[
                "show",
                "--numstat",
                "--format=",
                "refs/arks/lanes/la",
                "--",
                "pkg-a/x",
            ],
            GIT,
        ),
        "show",
    );
    assert!(stat.trim().starts_with("1\t0\t"), "one added line: {stat}");
}

#[test]
fn allow_revert_commits_the_removal_on_purpose() {
    let (_dir, root) = repo_with_one_lane_commit();
    put_back_to_head(&root);
    assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "undo", "--allow-revert"],
            &[],
        ),
        "commit --allow-revert",
    );
    let stat = assert_ok(
        &run_arks(
            &root,
            &[
                "show",
                "--numstat",
                "--format=",
                "refs/arks/lanes/la",
                "--",
                "pkg-a/x",
            ],
            GIT,
        ),
        "show",
    );
    assert!(
        stat.trim().starts_with("0\t1\t"),
        "one removed line: {stat}"
    );
}

#[test]
fn partial_edit_of_committed_content_still_commits() {
    let (_dir, root) = repo_with_one_lane_commit();
    // Not a whole-file revert: the committed line is replaced, not dropped to HEAD.
    fs::write(root.join("pkg-a/x"), body(&["la-rewritten"])).unwrap();
    let entry = status_json(&root);
    assert!(
        entry.get("reverted_paths").is_none(),
        "not reverted: {entry}"
    );
    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "two", "--all"], &[]),
        "lane commit two",
    );
}
