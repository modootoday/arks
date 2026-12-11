//! End-to-end CLI tests: every new lane commit carries its own `ChangeUid`, and
//! `--amend` keeps the identity of the commit it replaces (#952).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.12.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Lane Tester")
        .env("GIT_AUTHOR_EMAIL", "lane@example.com")
        .env("GIT_COMMITTER_NAME", "Lane Tester")
        .env("GIT_COMMITTER_EMAIL", "lane@example.com")
        .env("ARKS_ACTOR", "lane-tester")
        .env("ARKS_PERSONALITY", personality)
        .output()
        .expect("spawn arks")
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

fn body(extra: &[&str]) -> String {
    let mut s: String = (1..=30).map(|n| format!("{n}\n")).collect();
    for e in extra {
        s.push_str(e);
        s.push('\n');
    }
    s
}

fn repo_with_lane() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"], "arks"), "init");
    fs::write(root.join("pkg-a/x"), body(&[])).unwrap();
    ok(&run_arks(&root, &["add", "-A"], "arks"), "add");
    ok(
        &run_arks(&root, &["commit", "-m", "init"], "arks"),
        "commit",
    );
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    ok(
        &run_arks(&root, &["lane", "create", "la"], "arks"),
        "lane la",
    );
    ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            "arks",
        ),
        "lease",
    );
    (dir, root)
}

/// Commit `lines` to the lane (optionally amending) and return `(commit_oid, change_uid)`.
fn lane_commit(root: &Path, lines: &[&str], msg: &str, amend: bool) -> (String, String) {
    fs::write(root.join("pkg-a/x"), body(lines)).unwrap();
    let mut args = vec!["lane", "commit", "la", "-m", msg, "--json"];
    if amend {
        args.push("--amend");
    }
    let out: serde_json::Value =
        serde_json::from_str(&ok(&run_arks(root, &args, "arks"), "lane commit")).unwrap();
    (
        out["commit_oid"].as_str().unwrap().to_string(),
        out["change_uid"].as_str().unwrap().to_string(),
    )
}

/// `Arks-Change-Id` trailer values of the lane chain, newest first.
fn trailer_ids(root: &Path) -> Vec<String> {
    ok(
        &run_arks(
            root,
            &[
                "log",
                "--format=%(trailers:key=Arks-Change-Id,valueonly,separator=)",
                "main..refs/arks/lanes/la",
            ],
            "git",
        ),
        "log trailers",
    )
    .lines()
    .map(|l| l.trim().to_string())
    .filter(|l| !l.is_empty())
    .collect()
}

/// Commits `arks log -r k-<uid>` lists.
fn commits_of_change(root: &Path, uid: &str) -> Vec<String> {
    ok(
        &run_arks(root, &["log", "-r", &format!("k-{}", &uid[..8])], "arks"),
        "log -r",
    )
    .lines()
    .filter(|l| !l.trim().is_empty())
    .map(str::to_string)
    .collect()
}

#[test]
fn each_new_lane_commit_gets_its_own_change_id() {
    let (_dir, root) = repo_with_lane();
    let lane_uid = {
        let lanes: serde_json::Value = serde_json::from_str(&ok(
            &run_arks(&root, &["lane", "list", "--json"], "arks"),
            "lane list",
        ))
        .unwrap();
        lanes[0]["change_uid"].as_str().unwrap().to_string()
    };

    let (_, one) = lane_commit(&root, &["one"], "la one", false);
    let (_, two) = lane_commit(&root, &["one", "two"], "la two", false);
    let (three_oid, three) = lane_commit(&root, &["one", "two", "three"], "la three", false);

    assert_eq!(one, lane_uid, "the first commit takes the lane's change id");
    assert!(
        one != two && two != three && one != three,
        "{one} {two} {three}"
    );
    assert_eq!(
        trailer_ids(&root),
        vec![three.clone(), two.clone(), one.clone()]
    );

    for uid in [&one, &two, &three] {
        let commits = commits_of_change(&root, uid);
        assert_eq!(
            commits.len(),
            1,
            "a change id names one commit: {commits:?}"
        );
    }
    assert!(commits_of_change(&root, &three)[0].starts_with(&three_oid[..12]));

    // The lane keeps its own identity.
    let lanes: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(&root, &["lane", "list", "--json"], "arks"),
        "lane list",
    ))
    .unwrap();
    assert_eq!(lanes[0]["change_uid"], lane_uid.as_str());
}

#[test]
fn amend_keeps_the_change_id_of_the_commit_it_replaces() {
    let (_dir, root) = repo_with_lane();
    let (_, one) = lane_commit(&root, &["one"], "la one", false);
    let (_, two) = lane_commit(&root, &["one", "two"], "la two", false);
    let (amended_oid, amended) = lane_commit(&root, &["one", "two", "more"], "la two+", true);

    assert_eq!(amended, two, "amend keeps the replaced commit's change id");
    assert_eq!(trailer_ids(&root), vec![two.clone(), one]);
    let commits = commits_of_change(&root, &two);
    assert_eq!(commits.len(), 1, "one commit after amend: {commits:?}");
    assert!(commits[0].starts_with(&amended_oid[..12]));

    // A new commit after the amend is a new change again.
    let (_, three) = lane_commit(&root, &["one", "two", "more", "three"], "la three", false);
    assert_ne!(three, two);
}
