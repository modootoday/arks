//! `pull --rebase` when another process moves the branch during the replay:
//! `HEAD` does not go back onto it, and both sides keep their commits.
//!
//! Git behaviour, measured with git 2.43.0: `could not update
//! refs/heads/main`, exit code 1, `HEAD` detached at the replayed commits.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Pull Tester")
        .env("GIT_AUTHOR_EMAIL", "pull@example.com")
        .env("GIT_COMMITTER_NAME", "Pull Tester")
        .env("GIT_COMMITTER_EMAIL", "pull@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_INDEX_FILE")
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

fn commit(root: &Path, name: &str) {
    fs::write(root.join(name), format!("{name}\n")).unwrap();
    out(root, &["add", name]);
    out(root, &["commit", "-qm", name]);
}

/// `main` has `mine`, `up` has `theirs`, `other` has `third`. Checking out
/// `theirs` runs `script`, as another process would do it at that moment.
fn repo(script: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    fs::write(root.join(".gitattributes"), "theirs filter=other\n").unwrap();
    out(&root, &["add", ".gitattributes"]);
    commit(&root, "base");
    out(&root, &["branch", "up"]);
    out(&root, &["branch", "other"]);
    commit(&root, "mine");
    out(&root, &["switch", "-q", "up"]);
    commit(&root, "theirs");
    out(&root, &["switch", "-q", "other"]);
    commit(&root, "third");
    out(&root, &["switch", "-q", "main"]);
    let file = root.join(".git/other.sh");
    let arks = env!("CARGO_BIN_EXE_arks");
    fs::write(
        &file,
        format!("'{arks}' update-ref refs/heads/main refs/heads/other\n{script}\n"),
    )
    .unwrap();
    out(
        &root,
        &["config", "filter.other.smudge", "sh .git/other.sh"],
    );
    out(&root, &["config", "filter.other.required", "true"]);
    (dir, root)
}

fn subjects(root: &Path, rev: &str) -> String {
    out(root, &["log", "--format=%s", rev])
}

fn is_detached(root: &Path) -> bool {
    !arks(root, &["symbolic-ref", "-q", "HEAD"]).status.success()
}

#[test]
fn the_replayed_commits_stay_on_a_detached_head() {
    let (_dir, root) = repo("cat");
    let pull = arks(&root, &["pull", "--rebase", ".", "up"]);
    let text = String::from_utf8_lossy(&pull.stderr).into_owned();
    assert_eq!(pull.status.code(), Some(1), "{text}");
    assert!(text.contains("could not update refs/heads/main"), "{text}");
    assert_eq!(subjects(&root, "main"), "third\nbase\n");
    assert!(is_detached(&root));
    assert_eq!(subjects(&root, "HEAD"), "mine\ntheirs\nbase\n");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}

#[test]
fn a_replay_that_stops_goes_back_to_the_old_commit() {
    let (_dir, root) = repo("exit 1");
    let pull = arks(&root, &["pull", "--rebase", ".", "up"]);
    let text = String::from_utf8_lossy(&pull.stderr).into_owned();
    assert!(!pull.status.success());
    assert!(text.contains("was moved by another process"), "{text}");
    assert_eq!(subjects(&root, "main"), "third\nbase\n");
    assert!(is_detached(&root));
    assert_eq!(subjects(&root, "HEAD"), "mine\nbase\n");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}

/// As in git the edit is not applied to the detached commits.
#[test]
fn an_edit_stays_in_the_stash_when_the_branch_moved() {
    let (_dir, root) = repo("cat");
    fs::write(root.join("base"), "edited\n").unwrap();
    let pull = arks(&root, &["pull", "--rebase", "--autostash", ".", "up"]);
    assert_eq!(pull.status.code(), Some(1));
    assert_eq!(out(&root, &["stash", "list"]).lines().count(), 1);
    out(&root, &["stash", "pop"]);
    assert_eq!(fs::read_to_string(root.join("base")).unwrap(), "edited\n");
}
