//! End-to-end CLI tests for a `bisect start` that fails (#997): it leaves no
//! bisect state behind, so the next `bisect start` works and `bisect log`
//! says there is no bisect.
//!
//! Git behaviour: git-bisect(1) <https://git-scm.com/docs/git-bisect>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Bisect Tester")
        .env("GIT_AUTHOR_EMAIL", "bisect@example.com")
        .env("GIT_COMMITTER_NAME", "Bisect Tester")
        .env("GIT_COMMITTER_EMAIL", "bisect@example.com")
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

/// Six commits on `main`; each rewrites `a` and adds `f<n>`.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    for i in 1..=6 {
        fs::write(root.join("a"), format!("{i}\n")).unwrap();
        fs::write(root.join(format!("f{i}")), format!("{i}\n")).unwrap();
        out(&root, &["add", "a", &format!("f{i}")]);
        out(&root, &["commit", "-qm", &format!("c{i}")]);
    }
    (dir, root)
}

fn no_bisect_left(root: &Path) {
    assert_eq!(out(root, &["for-each-ref", "refs/bisect"]), "");
    assert_eq!(
        out(root, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "main"
    );
    let log = arks(root, &["bisect", "log"]);
    assert_eq!(log.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&log.stderr).contains("We are not bisecting."),
        "{}",
        String::from_utf8_lossy(&log.stderr)
    );
}

#[test]
fn a_start_refused_by_local_changes_leaves_no_bisect() {
    let (_dir, root) = repo();
    fs::write(root.join("a"), "dirty\n").unwrap();
    let o = arks(&root, &["bisect", "start", "HEAD", "HEAD~4"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .contains("Your local changes to the following files would be overwritten"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(fs::read_to_string(root.join("a")).unwrap(), "dirty\n");
    no_bisect_left(&root);

    // With the change out of the way the same start works.
    out(&root, &["checkout", "-q", "a"]);
    out(&root, &["bisect", "start", "HEAD", "HEAD~4"]);
    assert_eq!(
        out(&root, &["for-each-ref", "refs/bisect"]).lines().count(),
        2
    );
    out(&root, &["bisect", "reset"]);
    assert_eq!(out(&root, &["for-each-ref", "refs/bisect"]), "");
}

#[test]
fn a_start_with_bad_revisions_leaves_no_bisect() {
    let (_dir, root) = repo();
    // Good and bad the wrong way round.
    assert_eq!(
        arks(&root, &["bisect", "start", "HEAD~4", "HEAD"])
            .status
            .code(),
        Some(1)
    );
    no_bisect_left(&root);
    // A revision that does not exist.
    assert!(
        !arks(&root, &["bisect", "start", "HEAD", "no-such-rev", "--"])
            .status
            .success()
    );
    no_bisect_left(&root);
    out(&root, &["bisect", "start", "HEAD", "HEAD~4"]);
}
