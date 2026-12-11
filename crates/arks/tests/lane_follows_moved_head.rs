//! End-to-end CLI tests: a lane keeps working after the branch moved on with a
//! stock commit (#986, #978).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.8 items 5 and 6.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Anchor Tester")
        .env("GIT_AUTHOR_EMAIL", "anchor@example.com")
        .env("GIT_COMMITTER_NAME", "Anchor Tester")
        .env("GIT_COMMITTER_EMAIL", "anchor@example.com")
        .env("ARKS_ACTOR", "anchor-tester")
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

fn numbered(extra: &[&str]) -> String {
    let mut s: String = (1..=30).map(|n| format!("{n}\n")).collect();
    for e in extra {
        s.push_str(e);
        s.push('\n');
    }
    s
}

/// `main` with `pkg-a/x` and `pkg-c/z`, Kinetic enabled, lane `la` leased on `pkg-a`.
fn repo_with_empty_lane() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::create_dir_all(root.join("pkg-c")).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"], "arks"), "init");
    fs::write(root.join("pkg-a/x"), numbered(&[])).unwrap();
    fs::write(root.join("pkg-c/z"), "c\n").unwrap();
    ok(
        &run_arks(&root, &["add", "pkg-a/x", "pkg-c/z"], "arks"),
        "add",
    );
    ok(
        &run_arks(&root, &["commit", "-m", "init"], "arks"),
        "commit",
    );
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    ok(
        &run_arks(&root, &["lane", "create", "la"], "arks"),
        "lane create",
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

/// A commit made the way stock Git makes one: staged paths only, no hooks.
fn stock_commit(root: &Path, paths: &[&str], message: &str) {
    let mut add = vec!["add"];
    add.extend_from_slice(paths);
    ok(&run_arks(root, &add, "git"), "stock add");
    ok(
        &run_arks(root, &["commit", "-n", "-m", message], "git"),
        "stock commit",
    );
}

/// A `pre-commit` hook that records the staged set it sees.
fn install_recording_hook(root: &Path) -> PathBuf {
    let arks = env!("CARGO_BIN_EXE_arks").replace('\\', "/");
    let seen = root.join(".git/hook-seen.txt");
    let hook = root.join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\nARKS_PERSONALITY=git \"{arks}\" diff --cached --name-status > .git/hook-seen.txt\n"
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    seen
}

fn staged_seen(seen: &Path) -> Vec<String> {
    fs::read_to_string(seen)
        .expect("the hook ran")
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn empty_lane_commits_an_append_after_a_newer_commit_appended() {
    let (_dir, root) = repo_with_empty_lane();
    // The branch moves on: someone appends to the file the lane owns.
    fs::write(root.join("pkg-a/x"), numbered(&["human-tail"])).unwrap();
    stock_commit(&root, &["pkg-a/x"], "human: tail");

    // The lane appends right after that line.
    fs::write(root.join("pkg-a/x"), numbered(&["human-tail", "lane-tail"])).unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la tail"], "arks"),
        "lane commit",
    );

    let subjects = ok(
        &run_arks(
            &root,
            &["log", "--format=%s", "-3", "refs/arks/lanes/la"],
            "arks",
        ),
        "log",
    );
    assert_eq!(
        subjects.lines().collect::<Vec<_>>(),
        ["la tail", "human: tail", "init"],
        "the lane commit sits on the checked-out HEAD"
    );
    assert_eq!(
        fs::read_to_string(root.join("pkg-a/x"))
            .unwrap()
            .replace("\r\n", "\n"),
        numbered(&["human-tail", "lane-tail"])
    );

    // The lane can leave and come back.
    ok(
        &run_arks(&root, &["lane", "unapply", "la"], "arks"),
        "lane unapply",
    );
    assert!(
        !fs::read_to_string(root.join("pkg-a/x"))
            .unwrap()
            .contains("lane-tail")
    );
    ok(
        &run_arks(&root, &["lane", "apply", "la"], "arks"),
        "lane apply",
    );
    assert!(
        fs::read_to_string(root.join("pkg-a/x"))
            .unwrap()
            .contains("lane-tail")
    );
}

#[test]
fn hook_sees_only_the_lane_commits_own_change_after_stock_commits() {
    let (_dir, root) = repo_with_empty_lane();
    let seen = install_recording_hook(&root);

    // A stock commit edits one unrelated file and adds another.
    fs::write(root.join("pkg-c/z"), "c\nhuman\n").unwrap();
    fs::write(root.join("pkg-c/new.txt"), "n\n").unwrap();
    stock_commit(&root, &["pkg-c/z", "pkg-c/new.txt"], "human: c");

    fs::write(root.join("pkg-a/x"), numbered(&["a1"])).unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la one"], "arks"),
        "first lane commit",
    );
    assert_eq!(staged_seen(&seen), ["M pkg-a/x"], "first lane commit");

    // The lane now has a commit of its own and the branch moves on again.
    fs::write(root.join("pkg-c/z"), "c\nhuman\nhuman2\n").unwrap();
    stock_commit(&root, &["pkg-c/z"], "human: c2");

    fs::write(root.join("pkg-a/x"), numbered(&["a1", "a2"])).unwrap();
    fs::write(root.join("pkg-a/new.txt"), "a-new\n").unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la two"], "arks"),
        "second lane commit",
    );
    assert_eq!(
        staged_seen(&seen),
        ["A pkg-a/new.txt", "M pkg-a/x"],
        "second lane commit"
    );
}

#[test]
fn lane_created_from_another_revision_keeps_its_base() {
    let (_dir, root) = repo_with_empty_lane();
    let init = ok(
        &run_arks(&root, &["rev-parse", "HEAD"], "arks"),
        "rev-parse",
    )
    .trim()
    .to_string();
    fs::write(root.join("pkg-c/z"), "c\nhuman\n").unwrap();
    stock_commit(&root, &["pkg-c/z"], "human: c");

    // Created from the older commit on purpose, then the branch moves on again.
    ok(
        &run_arks(&root, &["lane", "create", "lfrom", "--from", &init], "arks"),
        "lane create --from",
    );
    fs::write(root.join("pkg-c/z"), "c\nhuman\nhuman2\n").unwrap();
    stock_commit(&root, &["pkg-c/z"], "human: c2");
    ok(&run_arks(&root, &["lane", "status"], "arks"), "lane status");

    let lanes: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(&root, &["lane", "list", "--json"], "arks"),
        "lane list",
    ))
    .unwrap();
    let base_of = |name: &str| {
        lanes
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["name"] == name)
            .unwrap()["base_commit_oid"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let head = ok(
        &run_arks(&root, &["rev-parse", "HEAD"], "arks"),
        "rev-parse",
    )
    .trim()
    .to_string();
    assert_eq!(base_of("lfrom"), init, "an explicit base is kept");
    assert_eq!(
        base_of("la"),
        head,
        "a lane created on the checkout follows it"
    );
}
