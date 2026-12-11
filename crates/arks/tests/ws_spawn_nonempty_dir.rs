//! End-to-end CLI tests for `arks ws spawn` into a target directory that already
//! exists (#984): a non-empty target is refused before anything is written, an
//! empty or absent target is accepted.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.3 item 3.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Ws Tester")
        .env("GIT_AUTHOR_EMAIL", "ws@example.com")
        .env("GIT_COMMITTER_NAME", "Ws Tester")
        .env("GIT_COMMITTER_EMAIL", "ws@example.com")
        .env("ARKS_ACTOR", "ws-tester")
        .env("ARKS_PERSONALITY", "arks")
        .output()
        .expect("spawn arks")
}

fn assert_ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Repo with one commit tracking `pkg-a/x`. Kinetic is enabled only on request, so
/// a test can check that a refused spawn does not enable it.
fn repo_with_commit(enable_kinetic: bool) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    assert_ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
    assert_ok(&run_arks(&root, &["add", "-A"]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    if enable_kinetic {
        assert_ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
    }
    (dir, root)
}

fn ws_count(root: &Path) -> usize {
    let listed: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["ws", "list", "--json"]),
        "ws list --json",
    ))
    .unwrap();
    listed.as_array().expect("ws list array").len()
}

/// A target holding a file at a tracked path and a file with another name.
fn taken_dir(parent: &Path) -> PathBuf {
    let taken = parent.join("taken");
    fs::create_dir_all(taken.join("pkg-a")).unwrap();
    fs::write(taken.join("keep"), "keep\n").unwrap();
    fs::write(taken.join("pkg-a/x"), "my notes\n").unwrap();
    taken
}

fn assert_taken_untouched(taken: &Path) {
    assert_eq!(
        fs::read_to_string(taken.join("pkg-a/x")).unwrap(),
        "my notes\n",
        "the file at a tracked path keeps its content"
    );
    assert_eq!(fs::read_to_string(taken.join("keep")).unwrap(), "keep\n");
    assert!(!taken.join(".git").exists(), "no gitfile is written");
    let mut names: Vec<String> = fs::read_dir(taken)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["keep", "pkg-a"], "no entry is added to the target");
}

#[test]
fn spawn_into_non_empty_dir_is_refused_and_changes_nothing() {
    for tier in ["--cow", "--physical"] {
        let (dir, root) = repo_with_commit(true);
        let taken = taken_dir(dir.path());

        let out = run_arks(&root, &["ws", "spawn", "w2", tier, "--dir", "../taken"]);
        assert!(!out.status.success(), "{tier}: non-empty target is refused");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("already exists"), "{tier}: {err}");
        assert!(err.contains("not empty"), "{tier}: {err}");
        assert!(err.contains("taken"), "{tier}: {err}");

        assert_taken_untouched(&taken);
        assert_eq!(ws_count(&root), 0, "{tier}: no workspace record");
        assert!(
            !root.join(".git/worktrees").exists(),
            "{tier}: no linked worktree entry"
        );
    }
}

#[test]
fn refused_spawn_does_not_enable_kinetic() {
    let (dir, root) = repo_with_commit(false);
    let taken = taken_dir(dir.path());
    assert!(!root.join(".git/arks/kinetic").exists());

    let out = run_arks(&root, &["ws", "spawn", "w2", "--cow", "--dir", "../taken"]);
    assert!(!out.status.success());
    assert_taken_untouched(&taken);
    assert!(
        !root.join(".git/arks/kinetic").exists(),
        "a refused spawn leaves Kinetic state uncreated"
    );
}

#[test]
fn spawn_into_non_empty_dir_is_refused_with_dir_equals_form() {
    let (dir, root) = repo_with_commit(true);
    let taken = taken_dir(dir.path());
    let arg = format!("--dir={}", taken.display());

    let out = run_arks(&root, &["ws", "spawn", "w2", "--cow", &arg]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("already exists"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_taken_untouched(&taken);
}

#[test]
fn spawn_into_non_empty_default_dir_is_refused() {
    let (dir, root) = repo_with_commit(true);
    // Default placement: sibling `<repo-parent>/.arks-workspaces/<repo-name>/wt-<id>`.
    let default_dir = dir.path().join(".arks-workspaces/ws/wt-w2");
    fs::create_dir_all(&default_dir).unwrap();
    fs::write(default_dir.join("keep"), "keep\n").unwrap();

    let out = run_arks(&root, &["ws", "spawn", "w2", "--cow"]);
    assert!(!out.status.success(), "non-empty default target is refused");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("already exists"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(default_dir.join("keep")).unwrap(),
        "keep\n"
    );
    assert!(!default_dir.join("pkg-a").exists());
    assert_eq!(ws_count(&root), 0);
}

#[test]
fn spawn_into_empty_existing_dir_is_accepted() {
    let (dir, root) = repo_with_commit(true);
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).unwrap();

    assert_ok(
        &run_arks(&root, &["ws", "spawn", "w3", "--cow", "--dir", "../empty"]),
        "ws spawn into an empty directory",
    );
    assert!(empty.join(".git").is_file(), "worktree gitfile is written");
    assert_eq!(
        fs::read_to_string(empty.join("pkg-a/x")).unwrap(),
        "1\n2\n3\n"
    );
    assert_eq!(ws_count(&root), 1);
}

#[test]
fn spawn_into_absent_dir_is_accepted() {
    let (dir, root) = repo_with_commit(true);
    let fresh = dir.path().join("fresh");

    assert_ok(
        &run_arks(&root, &["ws", "spawn", "w4", "--cow", "--dir", "../fresh"]),
        "ws spawn into an absent directory",
    );
    assert!(fresh.join(".git").is_file());
    assert_eq!(ws_count(&root), 1);
}
