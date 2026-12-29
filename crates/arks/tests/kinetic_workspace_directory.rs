//! `sandbox commit` of a workspace with a directory commits the files of the directory, also
//! after `ws exec` has worked in it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn arks(dir: &Path, args: &[&str]) -> Command {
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
    command
}

/// The words of a command that ends with 1.
fn refused(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
    String::from_utf8(out.stderr).unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args).output().unwrap();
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

/// Give the workspace `w` the record of 2.2.5 after `sandbox write`: `edits` are in the overlay
/// alone.
fn overlay_of_2_2_5(repo: &Path, edits: serde_json::Value) {
    ok(repo, &["ws", "exec", "w", "--read", "g"]);
    let place = repo.join(".git/arks/kinetic/workspaces/w.json");
    let text = fs::read_to_string(&place).unwrap();
    let mut record: serde_json::Value = serde_json::from_str(&text).unwrap();
    let memory = record["in_memory"].as_object_mut().unwrap();
    memory.remove("on_disk").unwrap();
    memory["overlay"] = edits;
    fs::write(&place, serde_json::to_string_pretty(&record).unwrap()).unwrap();
}

fn put(text: &str) -> serde_json::Value {
    serde_json::json!({ "Put": { "mode": "100644", "bytes": text.as_bytes() } })
}

#[test]
fn edits_in_the_overlay_alone_are_written_and_committed() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    let edits = serde_json::json!({ "g": put("3\n"), "d/new": put("n\n"), "out/f": "Delete" });
    overlay_of_2_2_5(&repo, edits);
    fs::write(tree.join("in/f"), "4\n").unwrap();
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["show", "HEAD:g"]), "3\n");
    assert_eq!(ok(&tree, &["show", "HEAD:in/f"]), "4\n");
    assert_eq!(ok(&tree, &FILES), "d/new\ng\nin/f\n");
    assert_eq!(fs::read_to_string(tree.join("g")).unwrap(), "3\n");
    assert_eq!(ok(&tree, &["status", "--porcelain"]), "");
}

#[test]
fn an_edit_in_the_overlay_alone_does_not_replace_one_in_the_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    let edits = serde_json::json!({ "g": put("3\n"), "new": put("n\n") });
    overlay_of_2_2_5(&repo, edits);
    fs::write(tree.join("g"), "4\n").unwrap();
    let error = refused(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert!(error.contains("\n  g\n"), "{error}");
    assert_eq!(fs::read_to_string(tree.join("g")).unwrap(), "4\n");
    assert!(!tree.join("new").exists());
    assert_eq!(ok(&tree, &["log", "-1", "--format=%s"]), "x\n");

    // The way on that the error names.
    assert_eq!(ok(&repo, &["ws", "exec", "w", "--read", "g"]), "3\n");
    ok(&repo, &["sandbox", "write", "w", "g", "--content", "5\n"]);
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["show", "HEAD:g"]), "5\n");
    assert_eq!(ok(&tree, &["show", "HEAD:new"]), "n\n");
}

/// 2.2.5 made the commit from the overlay, and the directory stayed behind.
#[test]
fn a_commit_that_is_not_in_the_directory_is_not_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    overlay_of_2_2_5(&repo, serde_json::json!({}));
    fs::write(tree.join("new"), "n\n").unwrap();
    ok(&tree, &["reset", "-q", "--hard", "HEAD~1"]);
    let error = refused(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    let commit = error.split_whitespace().last().unwrap();
    assert!(error.contains("merge it there first"), "{error}");
    ok(&tree, &["merge", "-q", commit]);
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["log", "-3", "--format=%s"]), "y\nx\none\n");
    assert_eq!(ok(&tree, &["show", "HEAD:new"]), "n\n");
}
