//! `stash@{<n>}` as a general revision (#927).
//!
//! The base of `<refname>@{<n>}` follows the gitrevisions `<refname>` lookup
//! order, so `stash` names `refs/stash`, not `refs/heads/stash`.
//! Cite: <https://git-scm.com/docs/gitrevisions>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Rev Tester")
        .env("GIT_AUTHOR_EMAIL", "rev@example.com")
        .env("GIT_COMMITTER_NAME", "Rev Tester")
        .env("GIT_COMMITTER_EMAIL", "rev@example.com")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let out = arks(cwd, args);
    assert!(
        out.status.success(),
        "arks {args:?} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo_with_two_stashes() -> (TempDir, String, String) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init", "-q", "."]);
    fs::write(root.join("a.txt"), "base\n").unwrap();
    ok(root, &["add", "a.txt"]);
    ok(root, &["commit", "-q", "-m", "base"]);

    fs::write(root.join("a.txt"), "base\nfirst\n").unwrap();
    ok(root, &["stash", "push", "-m", "first"]);
    let first = ok(root, &["rev-parse", "refs/stash"]);

    fs::write(root.join("a.txt"), "base\nsecond\n").unwrap();
    ok(root, &["stash", "push", "-m", "second"]);
    let second = ok(root, &["rev-parse", "refs/stash"]);

    assert_ne!(first, second);
    (dir, first, second)
}

#[test]
fn stash_selector_resolves_as_a_revision() {
    let (dir, first, second) = repo_with_two_stashes();
    let root = dir.path();

    assert_eq!(ok(root, &["log", "-1", "--format=%H", "stash@{0}"]), second);
    assert_eq!(ok(root, &["log", "-1", "--format=%H", "stash@{1}"]), first);
    assert_eq!(
        ok(root, &["log", "-1", "--format=%H", "refs/stash@{1}"]),
        first
    );
    assert!(ok(root, &["show", "--stat", "stash@{0}"]).contains("a.txt"));
}

#[test]
fn branch_selector_still_reads_the_branch_log() {
    let (dir, _, _) = repo_with_two_stashes();
    let root = dir.path();

    let branch = ok(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let head = ok(root, &["rev-parse", "HEAD"]);
    assert_eq!(
        ok(
            root,
            &["log", "-1", "--format=%H", &format!("{branch}@{{0}}")]
        ),
        head
    );

    let out = arks(root, &["log", "-1", "no-such-ref@{0}"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no-such-ref"), "stderr: {err}");
}
