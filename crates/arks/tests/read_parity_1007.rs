//! End-to-end CLI tests for read-verb parity (#1007): racily clean entries in
//! `diff-files` / `diff-index`, a `grep` pattern after `--`, and `bisect log`
//! outside a bisect.
//!
//! Git behaviour: Documentation/technical/racy-git (content decides for an
//! entry written in the same instant as the index), git-grep(1), git-bisect(1).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Read Tester")
        .env("GIT_AUTHOR_EMAIL", "read@example.com")
        .env("GIT_COMMITTER_NAME", "Read Tester")
        .env("GIT_COMMITTER_EMAIL", "read@example.com")
        .env("ARKS_PERSONALITY", "git")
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

fn out(root: &Path, args: &[&str]) -> String {
    ok(&run_arks(root, args), &args.join(" "))
}

fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), "1\n2\n3\n").unwrap();
    fs::write(root.join("g"), "x -ish y\nplain\n").unwrap();
    out(&root, &["add", "a", "g"]);
    out(&root, &["commit", "-m", "init"]);
    (dir, root)
}

#[test]
fn a_clean_tree_right_after_a_commit_is_reported_clean() {
    let (_dir, root) = repo();
    // Several commits in a row: every entry is written in the same instant as
    // the index, the racily clean case.
    for i in 0..5 {
        fs::write(root.join("a"), format!("1\n2\n3\n{i}\n")).unwrap();
        out(&root, &["commit", "-am", &format!("c{i}")]);
        assert_eq!(
            out(&root, &["diff-files", "--name-only"]),
            "",
            "diff-files after commit {i}"
        );
        assert_eq!(
            run_arks(&root, &["diff-index", "--quiet", "HEAD"])
                .status
                .code(),
            Some(0),
            "diff-index --quiet after commit {i}"
        );
    }

    // A real edit of the same size, made right away, is still reported.
    fs::write(root.join("a"), "1\n2\n3\nX\n").unwrap();
    assert_eq!(out(&root, &["diff-files", "--name-only"]).trim(), "a");
    assert_eq!(
        run_arks(&root, &["diff-index", "--quiet", "HEAD"])
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn grep_takes_a_pattern_after_the_double_dash() {
    let (_dir, root) = repo();
    assert_eq!(
        out(&root, &["grep", "-c", "-F", "--", "-ish"]).trim(),
        "g:1"
    );
    assert_eq!(
        out(&root, &["grep", "-n", "-F", "--", "-ish", "--", "g"]).trim(),
        "g:1:x -ish y"
    );
    // The argument after the pattern is a pathspec: no match in `a`.
    assert_eq!(
        run_arks(&root, &["grep", "-q", "-F", "--", "-ish", "a"])
            .status
            .code(),
        Some(1)
    );
    let none = run_arks(&root, &["grep", "--"]);
    assert_eq!(none.status.code(), Some(128));
    assert!(String::from_utf8_lossy(&none.stderr).contains("no pattern given"));
}

#[test]
fn bisect_log_outside_a_bisect_says_so() {
    let (_dir, root) = repo();
    let log = run_arks(&root, &["bisect", "log"]);
    assert_eq!(log.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&log.stderr).contains("We are not bisecting."),
        "{}",
        String::from_utf8_lossy(&log.stderr)
    );
}
