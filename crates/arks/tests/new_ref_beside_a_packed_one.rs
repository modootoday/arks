//! A name is refused when `packed-refs` holds a ref above or below it.
//!
//! Primary: git-check-ref-format(1), <https://git-scm.com/docs/git-check-ref-format>,
//! git-pack-refs(1), <https://git-scm.com/docs/git-pack-refs>, and measured
//! runs of stock Git.

use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let home = dir.join("no-home");
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("config"))
        .env("XDG_CONFIG_HOME", &home)
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .expect("spawn")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Runs `args` where `packed` is a packed ref and `HEAD` names `head`.
/// Gives back whether it succeeded, and the refs and `HEAD` afterwards.
fn outcome(program: &str, packed: &str, head: &str, args: &[&str]) -> (bool, String, String) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "c"]);
    git(root, &["update-ref", packed, "HEAD"]);
    git(root, &["pack-refs", "--all"]);
    git(root, &["symbolic-ref", "HEAD", head]);
    let out = run(program, root, args);
    (
        out.status.success(),
        git(root, &["for-each-ref", "--format=%(objectname) %(refname)"]),
        git(root, &["symbolic-ref", "HEAD"]),
    )
}

fn same_as_git(packed: &str, head: &str, args: &[&str], refused: bool) {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let stock = outcome("git", packed, head, args);
    assert_eq!(stock.0, !refused, "git {args:?} beside {packed}");
    let arks = outcome(ARKS, packed, head, args);
    assert_eq!(arks, stock, "{args:?} beside {packed}, HEAD {head}");
}

#[test]
fn the_first_commit_of_a_branch() {
    let commit = ["commit", "-q", "--allow-empty", "-m", "first"];
    for (packed, head, refused) in [
        ("refs/heads/same", "refs/heads/same/x", true),
        ("refs/heads/same/x", "refs/heads/same", true),
        ("refs/heads/same", "refs/heads/samex", false),
    ] {
        same_as_git(packed, head, &commit, refused);
    }
}

#[test]
fn the_first_note_of_a_notes_ref() {
    for (packed, notes, refused) in [
        ("refs/notes/same", "--ref=same/x", true),
        ("refs/notes/same/x", "--ref=same", true),
        ("refs/notes/same", "--ref=samex", false),
    ] {
        let add = ["notes", notes, "add", "-m", "n"];
        same_as_git(packed, "refs/heads/main", &add, refused);
    }
}
