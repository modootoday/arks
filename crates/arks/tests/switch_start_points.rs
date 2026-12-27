//! The words and the exit code when `checkout` and `switch` get a start that is no commit:
//! git-checkout(1), git-switch(1). Each case has fixed values, and is compared with stock git
//! where that is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Start Tester")
        .env("GIT_AUTHOR_EMAIL", "start@example.com")
        .env("GIT_COMMITTER_NAME", "Start Tester")
        .env("GIT_COMMITTER_EMAIL", "start@example.com")
        .output()
        .expect("spawn")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// The programs that a case runs with: arks, and git where it is installed.
fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    let mut programs = vec![ARKS];
    programs.extend(git.is_ok_and(|out| out.status.success()).then_some("git"));
    programs
}

fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a"), "one\n").unwrap();
    ok(root, &["add", "a"]);
    ok(root, &["commit", "-qm", "one"]);
    ok(root, &["branch", "side"]);
    ok(root, &["tag", "-am", "t", "tree", "HEAD^{tree}"]);
    fs::write(root.join("a"), "edited\n").unwrap();
    dir
}

fn refused(cases: &[(&[&str], String)], compare_words: bool) {
    for program in programs() {
        let dir = repository();
        let root = dir.path();
        for (args, message) in cases {
            let out = run(program, root, args);
            let said = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(128), "{program} {args:?}: {said}");
            if compare_words || program == ARKS {
                assert_eq!(said, format!("fatal: {message}\n"), "{program} {args:?}");
            }
            assert_eq!(ok(root, &["symbolic-ref", "HEAD"]), "refs/heads/main");
            let branches = ok(root, &["for-each-ref", "--format=%(refname)", "refs/heads"]);
            assert_eq!(branches, "refs/heads/main\nrefs/heads/side", "{args:?}");
            assert_eq!(fs::read_to_string(root.join("a")).unwrap(), "edited\n");
        }
    }
}

#[test]
fn a_name_that_is_nothing() {
    let new = |start: &str| {
        format!("'{start}' is not a commit and a branch 'n' cannot be created from it")
    };
    let detach =
        |start: &str| format!("git checkout: --detach does not take a path argument '{start}'");
    let none = |start: &str| format!("invalid reference: {start}");
    refused(
        &[
            (&["checkout", "-b", "n", "no"], new("no")),
            (&["checkout", "-B", "n", "HEAD~5"], new("HEAD~5")),
            (&["checkout", "--orphan", "n", "HEAD:x"], new("HEAD:x")),
            (&["checkout", "--detach", "no"], detach("no")),
            (&["checkout", "--detach", "HEAD~5"], detach("HEAD~5")),
            (&["checkout", "no", "--"], none("no")),
            (&["checkout", "no", "--", "a"], none("no")),
            (&["switch", "no"], none("no")),
            (&["switch", "-c", "n", "no"], none("no")),
            (&["switch", "-C", "side", "HEAD^"], none("HEAD^")),
            (&["switch", "--detach", "deadbeef"], none("deadbeef")),
            (&["switch", "--track", "origin/no"], none("origin/no")),
            (&["switch", "--orphan", "n", "no"], none("no")),
            (&["switch", "--track"], "--track needs a branch name".into()),
            (
                &["switch", "side", "a"],
                "only one reference expected".into(),
            ),
            (
                &["switch", "-c", "n", "HEAD", "--", "a"],
                "only one reference expected".into(),
            ),
        ],
        true,
    );
}

#[test]
fn a_tree_or_a_file() {
    let tree = |start: &str| format!("Cannot switch branch to a non-commit '{start}'");
    refused(
        &[
            (&["checkout", "HEAD^{tree}"], tree("HEAD^{tree}")),
            (&["checkout", "HEAD^{tree}", "--"], tree("HEAD^{tree}")),
            (
                &["checkout", "-f", "HEAD^{tree}", "--"],
                tree("HEAD^{tree}"),
            ),
            (&["checkout", "-b", "n", "tree"], tree("tree")),
            (&["checkout", "--detach", "tree"], tree("tree")),
            (&["switch", "HEAD^{tree}"], tree("HEAD^{tree}")),
            (&["switch", "-c", "n", "tree"], tree("tree")),
            (&["switch", "--detach", "tree"], tree("tree")),
        ],
        true,
    );
    let file = "unable to read tree (5626abf0f72e58d7a153368ba57db4c673c0e171)";
    let file = || file.to_string();
    refused(
        &[
            (&["checkout", "HEAD:a"], file()),
            (&["checkout", "-b", "n", "HEAD:a"], file()),
            (&["checkout", "--detach", "HEAD:a"], file()),
            (&["switch", "HEAD:a"], file()),
            (&["switch", "-c", "n", "HEAD:a"], file()),
        ],
        false,
    );
}

#[test]
fn a_log_that_is_too_short() {
    let log = || "log for 'HEAD' only has 1 entries".to_string();
    refused(
        &[
            (&["checkout", "HEAD@{9}"], log()),
            (&["checkout", "-b", "n", "HEAD@{9}"], log()),
            (&["checkout", "--detach", "HEAD@{9}"], log()),
            (&["switch", "HEAD@{9}"], log()),
            (&["switch", "-c", "n", "HEAD@{9}"], log()),
        ],
        true,
    );
}
