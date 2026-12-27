//! `rebase -i` when no commit is left to pick, and `rebase --root --onto` when the new base has
//! a change already (git-rebase(1)). Each case runs with git and with arks and has to end the
//! same.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    command.args(args).current_dir(root);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "Rebase Tester");
        command.env(format!("GIT_{role}_EMAIL"), "rebase@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "f() { cp \"$1\" list; }; f")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn")
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = run("git", root, args);
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {why}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn commit(root: &Path, file: &str, subject: &str) {
    fs::write(root.join(file), format!("{file}\n")).unwrap();
    git(root, &["add", file]);
    git(root, &["commit", "-qm", subject]);
}

/// `main` and `up` add `f` in commits of their own, `up` has one more; `behind` has none.
fn end(program: &str, branch: &str, args: &[&str]) -> (Option<i32>, String, String) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    commit(root, "keep", "base");
    git(root, &["branch", "behind"]);
    git(root, &["branch", "up"]);
    commit(root, "f", "mine");
    git(root, &["checkout", "-q", "up"]);
    commit(root, "f", "theirs");
    commit(root, "g", "more");
    git(root, &["checkout", "-q", branch]);
    let out = run(program, root, args);
    let list = fs::read_to_string(root.join("list")).unwrap_or_default();
    let list = list.lines().take_while(|l| !l.is_empty()).collect();
    let _ = fs::remove_file(root.join("list"));
    let state = [
        &["log", "--format=%s"][..],
        &["log", "-g", "--format=%gs"],
        &["branch", "--show-current"],
        &["status", "--porcelain"],
    ]
    .map(|args| git(root, args))
    .concat();
    (out.status.code(), list, state)
}

#[test]
fn an_interactive_rebase_without_a_commit_to_pick_goes_on() {
    for (branch, args) in [
        ("main", &["rebase", "-i", "up"][..]),
        ("behind", &["rebase", "-i", "up"]),
        ("behind", &["rebase", "-i", "--exec", "true", "up"]),
        ("behind", &["rebase", "-i", "behind"]),
    ] {
        let theirs = end("git", branch, args);
        assert_eq!((theirs.0, theirs.1.as_str()), (Some(0), "noop"), "{args:?}");
        assert_eq!(end(ARKS, branch, args), theirs, "{branch}: {args:?}");
    }
}

#[test]
fn a_rebase_from_the_root_leaves_out_what_the_new_base_has() {
    for apply in [false, true] {
        let mut args = vec!["rebase", "--root", "--onto", "up"];
        if apply {
            args.insert(1, "--apply");
        }
        let theirs = end("git", "main", &args);
        assert!(theirs.2.starts_with("more\ntheirs\nbase\n"), "{}", theirs.2);
        assert_eq!(end(ARKS, "main", &args), theirs, "{args:?}");
    }
}
