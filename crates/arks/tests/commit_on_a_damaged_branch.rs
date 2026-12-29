//! `commit` when the file of the current branch is damaged or names a commit that is not there:
//! git-commit(1). Each case has fixed values, and is compared with stock git where that is
//! installed.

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
        .env("GIT_AUTHOR_NAME", "Commit Tester")
        .env("GIT_AUTHOR_EMAIL", "commit@example.com")
        .env("GIT_COMMITTER_NAME", "Commit Tester")
        .env("GIT_COMMITTER_EMAIL", "commit@example.com")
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

const BROKEN: &str = "fatal: cannot lock ref 'HEAD': unable to resolve reference 'refs/heads/main': reference broken\n";
const MISSING: &str = "fatal: could not parse HEAD\n";

/// The branch, its log and the index.
fn state(root: &Path) -> (String, String, Vec<u8>) {
    (
        fs::read_to_string(root.join(".git/refs/heads/main")).unwrap(),
        fs::read_to_string(root.join(".git/logs/refs/heads/main")).unwrap(),
        run(ARKS, root, &["ls-files", "--stage"]).stdout,
    )
}

#[test]
fn no_commit_is_made() {
    let missing = "1234567890123456789012345678901234567890\n";
    let commands: [&[&str]; 6] = [
        &["-m", "two"],
        &["-qm", "two"],
        &["-qam", "two"],
        &["--allow-empty", "-m", "two"],
        &["--allow-empty", "-qm", "two"],
        &["-qm", "two", "a"],
    ];
    for program in programs() {
        for (content, message) in [("", BROKEN), ("nonsense\n", BROKEN), (missing, MISSING)] {
            for args in commands {
                let dir = TempDir::new().unwrap();
                let root = dir.path();
                ok(root, &["init", "-q", "-b", "main"]);
                fs::write(root.join("a"), "one\n").unwrap();
                fs::write(root.join("b"), "one\n").unwrap();
                ok(root, &["add", "a", "b"]);
                ok(root, &["commit", "-qm", "one"]);
                fs::write(root.join("a"), "edited\n").unwrap();
                fs::write(root.join("b"), "staged\n").unwrap();
                ok(root, &["add", "b"]);
                fs::write(root.join(".git/refs/heads/main"), content).unwrap();
                let before = state(root);
                let out = run(program, root, &[&["commit"], args].concat());
                let said = String::from_utf8_lossy(&out.stderr);
                let what = format!("{program} {args:?} {content:?}");
                assert_eq!(out.status.code(), Some(128), "{what}: {said}");
                assert_eq!(said, message, "{what}");
                assert_eq!(state(root), before, "{what}");
                assert_eq!(fs::read_to_string(root.join("a")).unwrap(), "edited\n");
            }
        }
    }
}
