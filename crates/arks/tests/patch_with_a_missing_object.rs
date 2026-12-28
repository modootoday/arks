//! `--patch` with an object that is not there: no file is written and nothing is staged.
//!
//! Cite: <https://git-scm.com/docs/git-add>.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `answers` is what the command reads: `y` to every question of `--patch`.
fn run(program: &str, dir: &Path, args: &[&str], answers: &str) -> Output {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that refuses may have ended before it reads.
    let _ = child.stdin.take().unwrap().write_all(answers.as_bytes());
    child.wait_with_output().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args, "");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `f` has other contents in the commit, in the index and in the work tree; `d/n` is unchanged.
/// The object that `gone` names is taken away.
fn repository(gone: Option<&str>) -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    fs::create_dir(top.join("d")).unwrap();
    fs::write(top.join("d/n"), "unchanged\n").unwrap();
    fs::write(top.join("f"), "recorded\n").unwrap();
    git(top, &["add", "f", "d/n"]);
    git(top, &["commit", "-qm", "one"]);
    fs::write(top.join("f"), "staged\n").unwrap();
    git(top, &["add", "f"]);
    fs::write(top.join("f"), "edited later\n").unwrap();
    if let Some(name) = gone {
        let object = git(top, &["rev-parse", name]);
        let (start, rest) = object.trim().split_at(2);
        let object = top.join(".git/objects").join(start).join(rest);
        fs::rename(object, top.join(".git/moved-away")).unwrap();
    }
    dir
}

/// The index, and the files of the work tree.
type State = (String, [Option<String>; 2]);

fn state(top: &Path) -> State {
    let files = ["f", "d/n"].map(|name| fs::read_to_string(top.join(name)).ok());
    (git(top, &["ls-files", "-s"]), files)
}

/// Run the command with git and with arks. Returns for each whether it ended well, whether
/// anything was changed, and what is there after it.
fn both(gone: Option<&str>, args: &[&str]) -> [(bool, bool, State); 2] {
    ["git", ARKS].map(|program| {
        let dir = repository(gone);
        let before = state(dir.path());
        let out = run(program, dir.path(), args, "y\ny\ny\n");
        let after = state(dir.path());
        (out.status.success(), before != after, after)
    })
}

fn refused(gone: &str, args: &[&str]) {
    for (ended_well, changed, _) in both(Some(gone), args) {
        assert_eq!(
            (ended_well, changed),
            (false, false),
            "{args:?} without {gone}"
        );
    }
}

#[test]
fn a_commit_that_is_gone_is_not_a_commit_without_files() {
    for args in [
        &["reset", "-p"][..],
        &["reset", "-p", "--", "f"],
        &["reset", "-p", "HEAD", "--", "f"],
        &["checkout", "-p", "HEAD", "--", "f"],
        &["restore", "--staged", "-p", "f"],
        &["restore", "--source=HEAD", "-p", "f"],
    ] {
        refused("HEAD", args);
    }
    refused("HEAD^{tree}", &["checkout", "-p", "HEAD", "--", "."]);
}

#[test]
fn a_recorded_file_that_is_gone_is_not_an_empty_one() {
    for args in [
        &["reset", "-p"][..],
        &["checkout", "-p", "HEAD", "--", "f"],
        &["checkout", "-p", "main", "--", "."],
        &["restore", "--source=HEAD", "-p", "f"],
        &["restore", "--staged", "-p", "f"],
        &["stash", "push", "-p"],
    ] {
        refused("HEAD:f", args);
    }
}

#[test]
fn a_staged_file_that_is_gone_is_not_an_empty_one() {
    for args in [
        &["add", "-p"][..],
        &["reset", "-p", "--", "f"],
        &["checkout", "-p", "--", "f"],
        &["restore", "-p", "f"],
        &["restore", "--staged", "-p", "f"],
        &["commit", "-p", "-m", "two"],
    ] {
        refused(":f", args);
    }
}

/// The hunks are those of the commit and the work tree. They do not apply to the index then, and
/// the second `y` writes them to the work tree alone.
#[test]
fn a_staged_file_that_is_gone_is_left_when_the_commit_is_asked_for() {
    let [stock, ours] = both(Some(":f"), &["checkout", "-p", "HEAD", "--", "f"]);
    assert_eq!(ours, stock);
    assert_eq!((ours.0, ours.2.1[0].as_deref()), (true, Some("recorded\n")));
}

#[test]
fn an_unchanged_file_that_is_gone_stops_nothing() {
    for args in [
        &["add", "-p"][..],
        &["reset", "-p"],
        &["checkout", "-p"],
        &["checkout", "-p", "HEAD", "--", "f"],
        &["restore", "-p", "."],
        &["restore", "--staged", "-p", "."],
    ] {
        let [stock, ours] = both(Some("HEAD:d/n"), args);
        assert_eq!(ours, stock, "{args:?}");
        assert!(ours.0 && ours.1, "{args:?}");
    }
}

#[test]
fn everything_unstaged_against_a_tree_without_files() {
    let tree = "--source=4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    let [stock, ours] = both(None, &["restore", tree, "--staged", "-p", "f"]);
    assert_eq!(ours, stock);
    assert!(ours.0 && ours.1);
}
