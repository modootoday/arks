//! `merge` and `pull` of several branches, one of which has a history of its own, compared with
//! git. Without `--allow-unrelated-histories` nothing is written; with it the merge waits, and so
//! does one with a conflict.
//!
//! Cite: git-merge(1), `--allow-unrelated-histories`, <https://git-scm.com/docs/git-merge>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_EDITOR", ":")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `main`, `a` and `b` begin at one commit; `un` and `un2` begin at none.
fn repository() -> TempDir {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    git(dir, &["init", "-q", "-b", "main"]);
    let commit = |name: &str| {
        fs::write(dir.join(name), format!("{name}\n")).unwrap();
        git(dir, &["add", name]);
        git(dir, &["commit", "-qm", name]);
    };
    commit("f");
    for name in ["a", "b"] {
        git(dir, &["checkout", "-qb", name, "main"]);
        commit(name);
    }
    for name in ["un", "un2"] {
        git(dir, &["checkout", "-q", "--orphan", name]);
        git(dir, &["rm", "-rfq", "."]);
        commit(name);
    }
    git(dir, &["checkout", "-q", "main"]);
    commit("w");
    outer
}

/// Exit code and reason of each command, and what is there after the last one.
fn ended(program: &str, before: &[&str], commands: &[&str]) -> (Vec<String>, String) {
    let outer = repository();
    let dir = outer.path();
    for command in before {
        git(dir, &command.split(' ').collect::<Vec<_>>());
    }
    let mut said = Vec::new();
    for command in commands {
        let out = run(program, dir, &command.split(' ').collect::<Vec<_>>());
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        let why = text.lines().find(|line| line.starts_with("fatal: "));
        said.push(format!("{:?} {why:?}", out.status.code()));
    }
    let mut left = git(dir, &["status", "--porcelain"]);
    left += &git(dir, &["log", "-1", "--format=%s|%P"]);
    left += &git(dir, &["ls-files", "-s"]);
    for name in [
        "MERGE_HEAD",
        "MERGE_MSG",
        "MERGE_MODE",
        "SQUASH_MSG",
        "ORIG_HEAD",
    ] {
        let text = fs::read_to_string(dir.join(".git").join(name)).ok();
        left += &format!("{name} {text:?}\n");
    }
    (said, left)
}

const REFUSED: &str = "Some(128) Some(\"fatal: refusing to merge unrelated histories\")";

#[test]
fn nothing_is_written_without_a_common_commit() {
    for command in [
        "merge a un",
        "merge un a",
        "merge un un2",
        "merge a b un",
        "merge -s ours a un",
        "merge -s resolve a un",
        "merge --squash a un",
        "merge --no-commit a un",
        "merge --ff-only a un",
        "merge --autostash a un",
        "pull -q --no-rebase . a un",
        "pull -q --no-rebase . un un2",
    ] {
        let git = ended("git", &[], &[command]);
        assert_eq!(git.0, [REFUSED], "{command}");
        assert_eq!(ended(ARKS, &[], &[command]), git, "{command}");
    }
}

/// `HEAD` has a commit in common with each of them, but no commit is in all three.
#[test]
fn the_commit_is_common_to_all() {
    let before = [
        "merge -q --allow-unrelated-histories -m both un",
        "checkout -q un",
        "commit -q --allow-empty -m more",
        "checkout -q main",
    ];
    let git = ended("git", &before, &["merge a un"]);
    assert_eq!(git.0, [REFUSED]);
    assert_eq!(ended(ARKS, &before, &["merge a un"]), git);
    let git = ended("git", &before, &["merge -q a b"]);
    assert_eq!(git.0, ["Some(0) None"]);
    assert_eq!(ended(ARKS, &before, &["merge -q a b"]), git);
}

#[test]
fn a_merge_that_is_allowed_waits_for_its_commit() {
    let allow = "--allow-unrelated-histories";
    for command in [
        format!("merge {allow} a un"),
        format!("merge {allow} un un2"),
        format!("merge {allow} --no-commit a un"),
        format!("merge {allow} --squash a un"),
        format!("pull -q --no-rebase {allow} . a un"),
    ] {
        let git = ended("git", &[], &[&command]);
        assert_eq!(git.0, ["Some(1) None"], "{command}");
        assert_eq!(ended(ARKS, &[], &[&command]), git, "{command}");
    }
    let commands = [&format!("merge {allow} a un"), "commit -q -m on"];
    let git = ended("git", &[], &commands);
    assert_eq!(git.0, ["Some(1) None", "Some(0) None"]);
    assert_eq!(ended(ARKS, &[], &commands), git);
}

/// The squashed commits are no parents, also when there was a conflict.
#[test]
fn a_squash_with_a_conflict_stays_a_squash() {
    let side = [
        "checkout -q --detach a",
        "mv -f a f",
        "commit -qm a2",
        "checkout -q --detach b",
        "mv -f b f",
        "commit -qm b2",
        "tag two",
        "checkout -q main",
    ];
    let mut before = side.to_vec();
    before.insert(3, "tag one");
    let commands = [
        "merge --squash one two",
        "checkout --theirs f",
        "add f",
        "commit -q --no-edit",
    ];
    for count in [1, 4] {
        let git = ended("git", &before, &commands[..count]);
        assert!(git.0[0].starts_with("Some(1) "), "{git:?}");
        assert_eq!(ended(ARKS, &before, &commands[..count]), git);
    }
}
