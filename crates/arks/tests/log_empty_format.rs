//! End-to-end CLI tests for an empty `--format` in `log` and `show`.
//!
//! Git behaviour: an empty user format prints no header, not even its line
//! ending, so only the requested diff output remains (git-log(1)
//! "PRETTY FORMATS"). Expected output observed with stock Git 2.43.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn out(cwd: &Path, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Fix Tester")
        .env("GIT_AUTHOR_EMAIL", "fix@example.com")
        .env("GIT_COMMITTER_NAME", "Fix Tester")
        .env("GIT_COMMITTER_EMAIL", "fix@example.com")
        .output()
        .expect("spawn arks");
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn empty_format_prints_no_header_line() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    out(root, &["init", "-b", "main"]);
    for name in ["a", "b"] {
        fs::write(root.join(name), "1\n").unwrap();
        out(root, &["add", name]);
        out(root, &["commit", "-m", name]);
    }
    for (args, expected) in [
        (&["log", "--format="][..], ""),
        (&["log", "--format=tformat:"], ""),
        (&["log", "--format=", "--name-only"], "b\na\n"),
        (&["log", "--format=", "--name-status"], "A\tb\nA\ta\n"),
        (&["show", "-s", "--format="], ""),
        (&["show", "--format=", "--name-only"], "b\n"),
        (&["show", "--format=", "--numstat"], "1\t0\tb\n"),
        // A format with text keeps its line.
        (&["log", "--format=%s"], "b\na\n"),
        (&["show", "-s", "--format=%b"], "\n"),
    ] {
        assert_eq!(out(root, args), expected, "{args:?}");
    }
}
