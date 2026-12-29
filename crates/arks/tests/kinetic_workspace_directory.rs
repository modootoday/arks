//! `sandbox commit` of a workspace with a directory commits the files of the directory, also
//! after `ws exec` has worked in it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn ok(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command.current_dir(dir).args(args).env("HOME", dir);
    for (name, value) in [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", ""),
        ("ARKS_ACTOR", "t"),
        ("GIT_AUTHOR_NAME", "n"),
        ("GIT_AUTHOR_EMAIL", "n@example.invalid"),
        ("GIT_COMMITTER_NAME", "n"),
        ("GIT_COMMITTER_EMAIL", "n@example.invalid"),
    ] {
        command.env(name, value);
    }
    let out = command.output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {:?} {error}", out.status);
    String::from_utf8(out.stdout).unwrap()
}

/// `in/f`, `out/f` and `g` are committed.
fn repository(dir: &Path) {
    fs::create_dir(dir).unwrap();
    ok(dir, &["init", "-q", "-b", "main"]);
    for (key, value) in [("maintenance.auto", "false"), ("core.autocrlf", "false")] {
        ok(dir, &["config", key, value]);
    }
    for name in ["in", "out"] {
        fs::create_dir(dir.join(name)).unwrap();
        fs::write(dir.join(name).join("f"), "1\n").unwrap();
    }
    fs::write(dir.join("g"), "1\n").unwrap();
    ok(dir, &["add", "."]);
    ok(dir, &["commit", "-q", "-m", "one"]);
}

/// The workspace `w` in a directory. `ws exec` has committed `g` in it.
fn workspace(repo: &Path) -> PathBuf {
    let tree = repo.with_extension("w");
    let place = tree.to_str().unwrap();
    ok(repo, &["ws", "spawn", "w", "--cow", "--dir", place]);
    let write = ["ws", "exec", "w", "--write", "g", "--content", "2\n"];
    ok(repo, &[&write[..], &["--commit", "-m", "x"]].concat());
    tree
}

const FILES: [&str; 4] = ["ls-tree", "-r", "--name-only", "HEAD"];

#[test]
fn an_edit_in_the_directory_is_in_the_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    // Not committed: a write and a deletion by `ws exec`, one by `sandbox write`, and edits.
    ok(
        &repo,
        &["ws", "exec", "w", "--write", "h", "--content", "h"],
    );
    ok(&repo, &["ws", "exec", "w", "--delete", "out/f"]);
    ok(&repo, &["sandbox", "write", "w", "s", "--content", "s"]);
    assert_eq!(fs::read_to_string(tree.join("s")).unwrap(), "s");
    fs::write(tree.join("g"), "3\n").unwrap();
    fs::remove_file(tree.join("in/f")).unwrap();
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["log", "-3", "--format=%s"]), "y\nx\none\n");
    assert_eq!(ok(&tree, &["show", "HEAD:g"]), "3\n");
    assert_eq!(ok(&tree, &FILES), "g\nh\ns\n");
    assert_eq!(ok(&tree, &["status", "--porcelain"]), "");

    // `ws exec` goes on from there, and drops nothing of it.
    let write = ["ws", "exec", "w", "--write", "h", "--content", "i"];
    ok(&repo, &[&write[..], &["--commit", "-m", "z"]].concat());
    assert_eq!(ok(&tree, &["show", "HEAD:g"]), "3\n");
    assert_eq!(ok(&tree, &["show", "HEAD:h"]), "i");
}

#[test]
fn a_commit_and_a_branch_of_the_directory_are_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    ok(&tree, &["switch", "-q", "-c", "topic"]);
    ok(&tree, &["commit", "-q", "--allow-empty", "-m", "by hand"]);
    fs::write(tree.join("g"), "3\n").unwrap();
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    let subjects = ok(&repo, &["log", "-3", "--format=%s", "topic"]);
    assert_eq!(subjects, "y\nby hand\nx\n");
    assert_eq!(ok(&tree, &["branch", "--show-current"]), "topic\n");
    assert_eq!(ok(&repo, &["log", "-1", "--format=%s", "main"]), "one\n");
}

#[test]
fn a_file_outside_of_a_sparse_checkout_is_not_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    ok(&repo, &["sparse-checkout", "set", "--cone", "in"]);
    let tree = workspace(&repo);
    assert!(!tree.join("out").exists());
    fs::write(tree.join("in/f"), "3\n").unwrap();
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["show", "HEAD:in/f"]), "3\n");
    assert_eq!(ok(&tree, &FILES), "g\nin/f\nout/f\n");
    assert_eq!(ok(&tree, &["status", "--porcelain"]), "");
    assert!(!tree.join("out").exists());
}

/// A workspace without a directory commits what was written into it.
#[test]
fn a_workspace_in_memory_commits_its_own_files() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    ok(&repo, &["ws", "spawn", "m", "--in-memory"]);
    ok(
        &repo,
        &["ws", "exec", "m", "--write", "g", "--content", "2\n"],
    );
    ok(&repo, &["sandbox", "write", "m", "s", "--content", "s"]);
    ok(&repo, &["sandbox", "commit", "m", "-m", "y"]);
    let list = ok(&repo, &["ws", "list", "--json"]);
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    let text = list.to_string();
    let at = text.find("\"current_commit_oid\":\"").unwrap() + 22;
    let commit = &text[at..at + 40];
    assert_eq!(ok(&repo, &["show", &format!("{commit}:g")]), "2\n");
    assert_eq!(ok(&repo, &["show", &format!("{commit}:s")]), "s");
}
