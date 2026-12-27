//! `checkout` and `switch` on a branch without a commit: git-checkout(1), git-switch(1). Each case
//! has fixed values, and is compared with stock git where that is installed.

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

const UNBORN: &str = "fatal: You are on a branch yet to be born\n";

/// HEAD, the index, the files and the branches.
fn state(root: &Path) -> (String, Vec<u8>, String, Vec<String>) {
    let heads = fs::read_dir(root.join(".git/refs/heads")).unwrap();
    let mut heads: Vec<String> = heads
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    heads.sort();
    (
        fs::read_to_string(root.join(".git/HEAD")).unwrap(),
        run(ARKS, root, &["ls-files", "--stage"]).stdout,
        fs::read_to_string(root.join("a")).unwrap(),
        heads,
    )
}

#[test]
fn before_the_first_commit() {
    let no_path = "error: pathspec 'HEAD' did not match any file(s) known to git\n";
    let cases: [(&[&str], i32, &str); 9] = [
        (&["checkout"], 128, UNBORN),
        (&["checkout", "-f"], 128, UNBORN),
        (&["checkout", "--detach"], 128, UNBORN),
        (&["checkout", "--detach", "--"], 128, UNBORN),
        (&["switch", "--detach"], 128, UNBORN),
        (&["checkout", "HEAD"], 1, no_path),
        (
            &["checkout", "-b", "n"],
            0,
            "Switched to a new branch 'n'\n",
        ),
        (&["switch", "-c", "n"], 0, "Switched to a new branch 'n'\n"),
        (
            &["checkout", "--orphan", "n"],
            0,
            "Switched to a new branch 'n'\n",
        ),
    ];
    for program in programs() {
        for (args, code, message) in cases {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            ok(root, &["init", "-q", "-b", "main"]);
            fs::write(root.join("a"), "one\n").unwrap();
            ok(root, &["add", "a"]);
            fs::write(root.join("a"), "edited\n").unwrap();
            let before = state(root);
            let out = run(program, root, args);
            let said = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(code), "{program} {args:?}: {said}");
            assert_eq!(said, message, "{program} {args:?}");
            let after = state(root);
            assert_eq!((&after.1, &after.2), (&before.1, &before.2), "{args:?}");
            if code != 0 {
                assert_eq!(after, before, "{program} {args:?}");
            }
        }
    }
}

/// The file of the current branch is empty, has other text, or names an object that is not
/// there. No command goes to another branch as if there had been no commit.
#[test]
fn a_damaged_branch_is_not_left() {
    let missing = "1234567890123456789012345678901234567890\n";
    let cases: [&[&str]; 9] = [
        &["checkout"],
        &["checkout", "-b", "n"],
        &["checkout", "-B", "n"],
        &["checkout", "-B", "main"],
        &["checkout", "--orphan", "n"],
        &["checkout", "--detach"],
        &["switch", "-c", "n"],
        &["switch", "-C", "main"],
        &["switch", "--detach"],
    ];
    for program in programs() {
        for content in ["", "nonsense\n", missing] {
            for args in cases {
                let dir = TempDir::new().unwrap();
                let root = dir.path();
                ok(root, &["init", "-q", "-b", "main"]);
                fs::write(root.join("a"), "one\n").unwrap();
                ok(root, &["add", "a"]);
                ok(root, &["commit", "-qm", "one"]);
                fs::write(root.join("a"), "edited\n").unwrap();
                let branch = root.join(".git/refs/heads/main");
                fs::write(&branch, content).unwrap();
                let before = state(root);
                let out = run(program, root, args);
                let said = String::from_utf8_lossy(&out.stderr);
                let what = format!("{program} {args:?} {content:?}");
                assert_eq!(out.status.code(), Some(128), "{what}: {said}");
                assert_eq!(said, UNBORN, "{what}");
                assert_eq!(state(root), before, "{what}");
                assert_eq!(fs::read_to_string(&branch).unwrap(), content, "{what}");
            }
        }
    }
}
