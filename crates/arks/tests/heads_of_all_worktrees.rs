//! `--all` means the `HEAD` of every worktree.
//!
//! Git behaviour: <https://git-scm.com/docs/git-rev-list> (`--all`, `--single-worktree`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

/// Exit code, output, messages.
fn run(cwd: &Path, args: &[&str]) -> (Option<i32>, Vec<u8>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-file"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .stdin(Stdio::null())
        .output()
        .expect("spawn arks");
    let message = String::from_utf8_lossy(&out.stderr).trim().to_string();
    (out.status.code(), out.stdout, message)
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let (code, out, message) = run(cwd, args);
    assert_eq!(code, Some(0), "{args:?}: {message}");
    String::from_utf8_lossy(&out).trim().to_string()
}

/// `one` is on `main`, `two` on the detached `HEAD` of the worktree `w` only.
fn repository() -> (TempDir, PathBuf, PathBuf) {
    let dir = TempDir::new().unwrap();
    let main = dir.path().join("main");
    let linked = dir.path().join("w");
    fs::create_dir(&main).unwrap();
    ok(&main, &["init", "-q", "-b", "main"]);
    ok(&main, &["commit", "-q", "--allow-empty", "-m", "one"]);
    ok(&main, &["worktree", "add", "-q", "--detach", "../w"]);
    ok(&linked, &["commit", "-q", "--allow-empty", "-m", "two"]);
    (dir, main, linked)
}

fn subjects(cwd: &Path, args: &[&str]) -> Vec<String> {
    let text = ok(cwd, &[&["log", "--format=%s"], args].concat());
    let mut lines: Vec<_> = text.lines().map(str::to_string).collect();
    lines.sort();
    lines
}

#[test]
fn log_and_rev_list_walk_from_the_head_of_every_worktree() {
    let (_dir, main, linked) = repository();
    assert_eq!(subjects(&main, &["--all"]), ["one", "two"]);
    assert_eq!(ok(&main, &["rev-list", "--all", "--count"]), "2");
    // The name of the other one has the worktree in it.
    assert_eq!(
        subjects(&main, &["--exclude=HEAD", "--all"]),
        ["one", "two"]
    );
    for pattern in ["*", "worktrees/*", "worktrees/w/HEAD"] {
        let exclude = format!("--exclude={pattern}");
        let left = subjects(&main, &[&exclude, "--all"]);
        assert!(!left.contains(&"two".to_string()), "{pattern}");
    }
    let left = subjects(&main, &["--exclude=w/HEAD", "--all"]);
    assert_eq!(left, ["one", "two"]);
    assert_eq!(subjects(&main, &["--branches"]), ["one"]);
    // The main one, seen from a linked one.
    ok(&main, &["checkout", "-q", "--detach"]);
    ok(&main, &["commit", "-q", "--allow-empty", "-m", "three"]);
    assert_eq!(subjects(&linked, &["--all"]), ["one", "three", "two"]);
}

#[test]
fn single_worktree_is_for_the_all_after_it() {
    let (_dir, main, _) = repository();
    assert_eq!(subjects(&main, &["--single-worktree", "--all"]), ["one"]);
    let after = subjects(&main, &["--all", "--single-worktree"]);
    assert_eq!(after, ["one", "two"]);
}

#[test]
fn pack_objects_takes_the_commits_of_every_worktree() {
    let (dir, main, linked) = repository();
    let two = ok(&linked, &["rev-parse", "HEAD"]);
    let args = ["pack-objects", "-q", "--all", "--stdout"];
    let (code, pack, message) = run(&main, &args);
    assert_eq!(code, Some(0), "{message}");
    fs::write(dir.path().join("all.pack"), pack).unwrap();
    ok(dir.path(), &["index-pack", "all.pack"]);
    let listed = ok(dir.path(), &["verify-pack", "-v", "all.pack"]);
    assert!(listed.contains(&two), "{listed}");
}

#[test]
fn fsck_does_not_call_the_commit_of_a_worktree_unreachable() {
    let (_dir, main, _) = repository();
    for logs in ["logs", "worktrees/w/logs"] {
        fs::remove_dir_all(main.join(".git").join(logs)).unwrap();
    }
    assert_eq!(ok(&main, &["fsck", "--unreachable"]), "");
}

#[test]
fn a_head_without_its_commit_is_an_error_and_an_unreadable_one_is_left_out() {
    let (_dir, main, _) = repository();
    let head = main.join(".git/worktrees/w/HEAD");
    fs::write(&head, format!("{}\n", "12".repeat(20))).unwrap();
    let (code, _, message) = run(&main, &["rev-list", "--all"]);
    assert_eq!(code, Some(128));
    assert_eq!(message, "fatal: bad object worktrees/w/HEAD");
    let (code, _, message) = run(&main, &["fsck"]);
    assert_eq!(code, Some(2));
    let expected = format!("worktrees/w/HEAD: invalid sha1 pointer {}", "12".repeat(20));
    assert!(message.contains(&expected), "{message}");
    fs::write(&head, "junk\n").unwrap();
    assert_eq!(subjects(&main, &["--all"]), ["one"]);
}
