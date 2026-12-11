//! End-to-end CLI tests for `switch --orphan` removing emptied directories
//! (#1014 item 3) and the colours of `status --short` (#1017 item 5).
//!
//! Git behaviour: git-switch(1) `--orphan` (all tracked files are removed),
//! git-status(1) "Short Format" and git-config(1) `color.status` / `color.ui`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Status Tester")
        .env("GIT_AUTHOR_EMAIL", "status@example.com")
        .env("GIT_COMMITTER_NAME", "Status Tester")
        .env("GIT_COMMITTER_EMAIL", "status@example.com")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d/deep")).unwrap();
    fs::create_dir_all(root.join("k")).unwrap();
    out(&root, &["init", "-b", "main"]);
    for (path, text) in [
        ("a", "a\n"),
        ("b", "b\n"),
        ("c", "c\n"),
        ("d/t", "h\n"),
        ("d/deep/k", "k\n"),
        ("k/tracked", "kk\n"),
        (".gitignore", "*.log\n"),
    ] {
        fs::write(root.join(path), text).unwrap();
    }
    out(
        &root,
        &["add", "a", "b", "c", "d", "k/tracked", ".gitignore"],
    );
    out(&root, &["commit", "-m", "init"]);
    (dir, root)
}

#[test]
fn switch_orphan_removes_directories_it_emptied() {
    let (_dir, root) = repo();
    fs::create_dir_all(root.join("e")).unwrap();
    fs::write(root.join("e/untracked"), "u\n").unwrap();
    fs::write(root.join("k/extra"), "x\n").unwrap();

    out(&root, &["switch", "--orphan", "o"]);

    // Directories that held only tracked files are gone.
    assert!(!root.join("d").exists(), "d/ and d/deep/ should be removed");
    assert!(!root.join("a").exists());
    // A directory that still holds an untracked file stays, with the file.
    assert!(root.join("k/extra").is_file());
    assert!(!root.join("k/tracked").exists());
    assert!(root.join("e/untracked").is_file());
    assert!(root.join(".git").is_dir());
}

/// Staged + unstaged `a`, unstaged `b`, staged deletion of `c`, staged rename
/// `d/t` -> `d/t2`, untracked `new`, ignored `x.log`.
fn dirty(root: &Path) {
    fs::write(root.join("a"), "a\n1\n").unwrap();
    out(root, &["add", "a"]);
    fs::write(root.join("a"), "a\n1\n2\n").unwrap();
    fs::write(root.join("b"), "b\n3\n").unwrap();
    out(root, &["rm", "-q", "c"]);
    out(root, &["mv", "d/t", "d/t2"]);
    fs::write(root.join("new"), "n\n").unwrap();
    fs::write(root.join("x.log"), "l\n").unwrap();
}

const G: &str = "\x1b[32m";
const R: &str = "\x1b[31m";
const N: &str = "\x1b[m";

#[test]
fn short_status_is_coloured_when_colour_is_always() {
    let (_dir, root) = repo();
    dirty(&root);
    let expected = format!(
        "{G}M{N}{R}M{N} a\n {R}M{N} b\n{G}D{N}  c\n{G}R{N}  d/t -> d/t2\n{R}??{N} new\n{R}!!{N} x.log\n"
    );
    assert_eq!(
        out(
            &root,
            &["-c", "color.ui=always", "status", "-s", "--ignored"]
        ),
        expected
    );
    // `color.status` wins over `color.ui`.
    assert_eq!(
        out(
            &root,
            &[
                "-c",
                "color.ui=never",
                "-c",
                "color.status=always",
                "status",
                "-s",
                "--ignored"
            ]
        ),
        expected
    );
    // The branch header: the branch in green, a detached HEAD in red.
    let header = |root: &Path| {
        out(root, &["-c", "color.ui=always", "status", "-sb"])
            .lines()
            .next()
            .unwrap()
            .to_string()
    };
    assert_eq!(header(&root), format!("## {G}main{N}"));
    out(&root, &["checkout", "-q", "--detach"]);
    assert_eq!(header(&root), format!("## {R}HEAD (no branch){N}"));
}

#[test]
fn short_status_is_plain_when_not_asked_for_colour() {
    let (_dir, root) = repo();
    dirty(&root);
    let plain = "MM a\n M b\nD  c\nR  d/t -> d/t2\n?? new\n";
    // `never`, and `auto` when the output is not a terminal.
    assert_eq!(out(&root, &["-c", "color.ui=never", "status", "-s"]), plain);
    assert_eq!(out(&root, &["-c", "color.ui=auto", "status", "-s"]), plain);
    assert_eq!(out(&root, &["status", "-s"]), plain);
    // `--porcelain` is never coloured.
    assert_eq!(
        out(&root, &["-c", "color.ui=always", "status", "--porcelain"]),
        "MM a\n M b\nD  c\nR  d/t -> d/t2\n?? new\n"
    );
}
