//! A path that goes above the top of the work tree is refused, also when it comes back.
//!
//! Cite: <https://git-scm.com/docs/gitglossary> ("pathspec"),
//! <https://git-scm.com/docs/git> (`GIT_WORK_TREE`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const FILES: [&str; 3] = ["a", "d/f", "untracked"];

fn run(program: &str, dir: &Path, args: &[&str], of: Option<&Path>) -> Output {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    if let Some(top) = of {
        command.env("GIT_DIR", top.join(".git"));
        command.env("GIT_WORK_TREE", top);
    }
    command.output().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args, None);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// The repository `w` in a directory of its own: two commits, then an edit of `a` and `d/f`
/// and the file `untracked`.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path().join("w");
    fs::create_dir_all(top.join("d")).unwrap();
    git(&top, &["init", "-q", "-b", "main"]);
    for text in ["one\n", "two\n"] {
        fs::write(top.join("a"), text).unwrap();
        fs::write(top.join("d/f"), text).unwrap();
        git(&top, &["add", "a", "d/f"]);
        git(&top, &["commit", "-qm", text]);
    }
    for name in FILES {
        fs::write(top.join(name), "edited\n").unwrap();
    }
    dir
}

/// Where a command is started.
#[derive(Clone, Copy, PartialEq)]
enum Start {
    /// This directory of the work tree.
    In(&'static str),
    /// Outside of it, with `GIT_DIR` and `GIT_WORK_TREE`.
    Outside,
    #[cfg(unix)]
    /// The work tree through a link beside it.
    Link,
}

type State = (String, Vec<Option<String>>);

fn slashed(path: &Path) -> String {
    let path = path.display().to_string();
    match cfg!(windows) {
        true => path.replace('\\', "/"),
        false => path,
    }
}

/// Run a command with both programs. The exit code, the message, the index and the files have
/// to be the same. `TOP` in an argument is the top of the work tree. The last value tells
/// whether anything has changed.
fn same(start: Start, args: &[&str]) -> (Option<i32>, bool) {
    let mut seen = Vec::new();
    for program in ["git", ARKS] {
        let dir = repository();
        let place = dir.path().canonicalize().unwrap();
        let top = dir.path().join("w");
        let state = || -> State {
            let files = FILES.map(|name| fs::read_to_string(top.join(name)).ok());
            (git(&top, &["ls-files", "-s"]), files.to_vec())
        };
        let before = state();
        // With `/` on Windows too: the message has the path as it was typed.
        let shown = slashed(&top);
        let args: Vec<String> = args.iter().map(|a| a.replace("TOP", &shown)).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = match start {
            Start::In(below) => run(program, &top.join(below), &args, None),
            Start::Outside => run(program, dir.path(), &args, Some(&top)),
            #[cfg(unix)]
            Start::Link => {
                std::os::unix::fs::symlink(&top, dir.path().join("link")).unwrap();
                run(program, &dir.path().join("link"), &args, None)
            }
        };
        let after = state();
        let error = String::from_utf8(out.stderr).unwrap();
        let error = error
            .replace(&place.display().to_string(), "PLACE")
            .replace(&dir.path().display().to_string(), "PLACE")
            .replace(&slashed(dir.path()), "PLACE");
        // Windows: the directory of the message may be written in another way.
        let error = match cfg!(windows) {
            true => error.split(" at '").next().unwrap().to_string(),
            false => error,
        };
        let changed = before != after;
        seen.push((out.status.code(), error, after, changed));
    }
    let ours = seen.pop().unwrap();
    assert_eq!(ours, seen[0], "{args:?}");
    (ours.0, ours.3)
}

const COMMANDS: [&[&str]; 25] = [
    &["checkout", "--"],
    &["checkout", "HEAD~1", "--"],
    &["restore"],
    &["restore", "--staged", "-s", "HEAD~1"],
    &["reset", "-q", "HEAD~1", "--"],
    &["rm", "-qf"],
    &["rm", "-q", "--cached"],
    &["clean", "-fdq", "--"],
    &["stash", "push", "-q", "--"],
    &["add"],
    &["add", "-u"],
    &["commit", "-qm", "m", "--"],
    &["commit", "-qm", "m", "-i", "--"],
    &["update-index"],
    &["update-index", "--force-remove"],
    &["diff", "--name-only", "--"],
    &["diff", "--cached", "--name-only", "HEAD~1", "--"],
    &["diff-index", "--name-only", "HEAD", "--"],
    &["diff-files", "--name-only", "--"],
    &["diff-tree", "-r", "--name-only", "HEAD~1", "HEAD", "--"],
    &["ls-files"],
    &["ls-tree", "HEAD"],
    &["grep", "edited", "--"],
    &["blame"],
    &["check-attr", "text", "--"],
];

#[test]
fn a_path_that_leaves_is_refused() {
    for command in COMMANDS {
        for (start, path) in [
            ("", "../w/a"),
            ("", "../a"),
            ("", "d/../../w/a"),
            ("d", "../../w/a"),
            ("d", "../../a"),
        ] {
            let mut args = command.to_vec();
            args.push(path);
            let (code, changed) = same(Start::In(start), &args);
            assert_eq!((code, changed), (Some(128), false), "{args:?} in {start:?}");
        }
    }
}

#[test]
fn update_index_passes_over_the_top() {
    for (start, path) in [("", "."), ("d", ".."), ("d", "../"), ("", "TOP")] {
        for command in [&["update-index"][..], &["update-index", "--force-remove"]] {
            let mut args = command.to_vec();
            args.push(path);
            let result = same(Start::In(start), &args);
            assert_eq!(result, (Some(0), false), "{args:?} in {start:?}");
        }
    }
}

#[test]
fn bisect_start_takes_a_path_that_leaves() {
    for path in ["../w/a", "../a"] {
        for program in ["git", ARKS] {
            let dir = repository();
            let args = ["bisect", "start", "--", path];
            let out = run(program, &dir.path().join("w"), &args, None);
            assert_eq!(out.status.code(), Some(0), "{program} {path}: {out:?}");
        }
    }
}

#[test]
fn an_untracked_file_stays() {
    for args in [
        ["clean", "-fdq", "../w/untracked"],
        ["add", "-f", "../w/untracked"],
    ] {
        assert_eq!(same(Start::In(""), &args), (Some(128), false), "{args:?}");
    }
    let args = ["check-ignore", "../w/untracked"];
    assert_eq!(same(Start::In(""), &args), (Some(128), false));
}

#[test]
fn a_path_that_only_touches_the_top_is_taken() {
    for args in [
        &["checkout", "--", ".."][..],
        &["checkout", "--", "s/../f"],
        &["checkout", "--", "../a"],
        &["restore", "../d/../a"],
        &["add", ".."],
        &["add", "../"],
        &["rm", "-qf", "s/../f"],
        &["commit", "-qm", "m", "--", ".."],
        &["update-index", "../a"],
    ] {
        assert_eq!(same(Start::In("d"), args), (Some(0), true), "{args:?}");
    }
    for args in [
        &["diff", "--name-only", "--", ".."][..],
        &["diff-files", "--name-only", "--", "s/../f"],
        &["ls-files", ".."],
        &["ls-tree", "HEAD", "../a"],
        &["grep", "edited", "--", ".."],
    ] {
        assert_eq!(same(Start::In("d"), args), (Some(0), false), "{args:?}");
    }
}

#[test]
fn an_absolute_path_into_the_work_tree_is_taken() {
    for path in ["TOP/a", "TOP/../w/a", "TOP/d/../a"] {
        for command in [&["checkout", "--"][..], &["restore"], &["add"]] {
            let mut args = command.to_vec();
            args.push(path);
            assert_eq!(same(Start::In("d"), &args), (Some(0), true), "{args:?}");
        }
    }
    let args = ["checkout", "--", "TOP/../a"];
    assert_eq!(same(Start::In("d"), &args), (Some(128), false));
}

#[test]
fn outside_of_the_work_tree_paths_count_from_its_top() {
    for command in [&["checkout", "--"][..], &["restore"], &["add"]] {
        for (path, result) in [
            ("a", (Some(0), true)),
            ("d/f", (Some(0), true)),
            ("w/../a", (Some(0), true)),
            ("../w/a", (Some(128), false)),
        ] {
            let mut args = command.to_vec();
            args.push(path);
            assert_eq!(same(Start::Outside, &args), result, "{args:?}");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_start_through_a_link_is_a_start_at_the_top() {
    for command in [&["checkout", "--"][..], &["restore"], &["add"]] {
        for (path, result) in [
            ("a", (Some(0), true)),
            ("d/../a", (Some(0), true)),
            ("../w/a", (Some(128), false)),
            ("../link/a", (Some(128), false)),
        ] {
            let mut args = command.to_vec();
            args.push(path);
            assert_eq!(same(Start::Link, &args), result, "{args:?}");
        }
    }
}
