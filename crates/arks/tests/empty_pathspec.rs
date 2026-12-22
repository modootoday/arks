//! An empty pathspec, as an unset variable leaves it in `rm -rf "$x"`, is
//! refused before anything is read or written, with the message and the exit
//! code of stock git.
//!
//! Every case has a small repository of its own in a temporary directory.
//! The comparison with git is skipped when `git` is not on PATH.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const MESSAGE: &str = "fatal: empty string is not a valid pathspec. please use . instead if you meant to match all paths";

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let above = dir.parent().unwrap();
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(dir)
        .env("GIT_CEILING_DIRECTORIES", above)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", above.join("no-such-config"))
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Pathspec Tester")
        .env("GIT_AUTHOR_EMAIL", "pathspec@example.com")
        .env("GIT_COMMITTER_NAME", "Pathspec Tester")
        .env("GIT_COMMITTER_EMAIL", "pathspec@example.com")
        .output()
        .expect("spawn")
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = run(ARKS, dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// One commit, a staged change in `b`, unstaged changes in `a` and `s/c`, and
/// an untracked file; with `conflict`, a stopped merge in `b` instead.
fn repository(root: &Path, conflict: bool) {
    fs::create_dir_all(root).unwrap();
    ok(root, &["init", "-q", "-b", "main", "."]);
    for name in ["a", "b", "s/c"] {
        write(root, name, "one\n");
    }
    ok(root, &["add", "."]);
    ok(root, &["commit", "-q", "-m", "one"]);
    if conflict {
        ok(root, &["checkout", "-q", "-b", "side"]);
        write(root, "b", "side\n");
        ok(root, &["commit", "-q", "-a", "-m", "side"]);
        ok(root, &["checkout", "-q", "main"]);
        write(root, "b", "main\n");
        ok(root, &["commit", "-q", "-a", "-m", "main"]);
        assert!(!run(ARKS, root, &["merge", "side"]).status.success());
        write(root, "b", "resolved by hand\n");
    } else {
        write(root, "b", "staged\n");
        ok(root, &["add", "b"]);
    }
    write(root, "a", "edited\n");
    write(root, "s/c", "edited\n");
    write(root, "new", "untracked\n");
}

/// The files of the work tree, the index, the commit and the stash.
fn state(root: &Path) -> (BTreeMap<String, String>, String) {
    let mut files = BTreeMap::new();
    for name in ["a", "b", "s/c", "new"] {
        let text = fs::read_to_string(root.join(name)).unwrap_or("(deleted)".into());
        files.insert(name.to_string(), text);
    }
    let rest = [
        ok(root, &["ls-files", "-s"]),
        ok(root, &["rev-parse", "HEAD"]),
        ok(root, &["stash", "list"]),
    ];
    (files, rest.concat())
}

/// `args` is refused with git's message and nothing has changed.
fn refused(args: &[&str], conflict: bool) {
    refused_with(128, args, conflict);
}

fn refused_with(code: i32, args: &[&str], conflict: bool) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root, conflict);
    let before = state(&root);
    let out = run(ARKS, &root, args);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(state(&root), before, "{args:?} changed something: {err}");
    assert_eq!(out.status.code(), Some(code), "{args:?}: {err}");
    assert_eq!(err.trim_end(), MESSAGE, "{args:?}");
    assert!(out.stdout.is_empty(), "{args:?} printed something");
    if git_available() {
        let git = run("git", &root, args);
        assert_eq!(git.status.code(), Some(128), "git {args:?}");
        assert_eq!(
            String::from_utf8_lossy(&git.stderr).trim_end(),
            MESSAGE,
            "git {args:?}"
        );
    }
}

#[test]
fn rm_refuses_an_empty_pathspec() {
    for args in [
        &["rm", "-rf", ""][..],
        &["rm", "-rf", "a", ""],
        &["rm", "-r", ""],
        &["rm", "-r", "--cached", ""],
        &["rm", "-rf", "--ignore-unmatch", ""],
    ] {
        refused(args, false);
    }
}

#[test]
fn restore_and_checkout_refuse_an_empty_pathspec() {
    for args in [
        &["restore", ""][..],
        &["restore", "a", ""],
        &["restore", "--staged", ""],
        &["restore", "--source=HEAD", "-S", "-W", ""],
        &["checkout", "--", ""],
        &["checkout", "--", "a", ""],
        &["checkout", "HEAD", "--", ""],
        &["checkout", ""],
        &["checkout", "-f", ""],
    ] {
        refused(args, false);
    }
    for args in [
        &["restore", "--ours", "b", ""][..],
        &["restore", "--theirs", ""],
        &["restore", "--merge", "b", ""],
        &["checkout", "--ours", "--", "b", ""],
        &["checkout", "--merge", "--", "b", ""],
    ] {
        refused(args, true);
    }
}

#[test]
fn commands_that_write_the_index_refuse_an_empty_pathspec() {
    for args in [
        &["reset", "--", ""][..],
        &["reset", "HEAD", "--", "a", ""],
        &["add", ""],
        &["add", "a", ""],
        &["add", "-u", ""],
        &["add", "-A", ""],
        &["add", "-n", ""],
        &["commit", "-q", "-m", "x", ""],
        &["commit", "-q", "-m", "x", "--", "a", ""],
        &["commit", "-q", "-m", "x", "-i", ""],
        &["stash", "push", "--", ""],
        &["stash", "push", "-m", "x", "a", ""],
        &["clean", "-fd", ""],
        &["clean", "-fd", "s", ""],
    ] {
        refused(args, false);
    }
}

#[test]
fn reading_commands_refuse_an_empty_pathspec() {
    for args in [
        &["diff", "--", ""][..],
        &["diff", "--cached", "--", ""],
        &["diff", "HEAD", "--", "a", ""],
        &["diff-files", "--", ""],
        &["diff-index", "HEAD", "--", ""],
        &["diff-tree", "-r", "HEAD", "--", ""],
        &["log", "--oneline", "--", ""],
        &["show", "--stat", "HEAD", "--", ""],
        &["ls-files", ""],
        &["ls-files", "-o", ""],
        &["grep", "one", "--", "a", ""],
        &["grep", "one", "HEAD", "--", ""],
    ] {
        refused(args, false);
    }
    // Every failure of `status` ends with 1 here, whatever its cause.
    refused_with(1, &["status", "-s", ""], false);
    refused_with(1, &["status", "-s", "--", "a", ""], false);
}

#[test]
fn arguments_that_are_no_pathspecs_keep_their_own_message() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root, false);
    for (args, message) in [
        (
            &["mv", "a", ""][..],
            "fatal: can not move directory into itself, source=a, destination=a",
        ),
        (&["blame", ""], "fatal: no such path '' in HEAD"),
        (&["diff", ""], "fatal: ambiguous argument ''"),
        (&["log", "--oneline", ""], "fatal: ambiguous argument ''"),
    ] {
        let mut programs = vec![ARKS];
        if git_available() {
            programs.push("git");
        }
        for program in programs {
            let out = run(program, &root, args);
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(out.status.code(), Some(128), "{program} {args:?}: {err}");
            assert!(err.starts_with(message), "{program} {args:?}: {err}");
        }
    }
    // `.` still means everything below the current directory.
    ok(&root, &["restore", "."]);
    assert_eq!(fs::read_to_string(root.join("a")).unwrap(), "one\n");
}
