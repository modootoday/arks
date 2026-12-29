//! `read-tree -u` before anything is changed: untracked files in the way stay, and so does the
//! directory the command is started in.
//!
//! Cite: <https://git-scm.com/docs/git-read-tree> (`-m`, `--reset`, `-u`, `-n`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `main` has `a`. `file` has also `f` and `d/f`, and `inside` has `f/x`.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    fs::write(top.join("a"), "a\n").unwrap();
    git(top, &["add", "a"]);
    git(top, &["commit", "-qm", "main"]);
    for (branch, files) in [("file", &["f", "d/f"][..]), ("inside", &["f/x"])] {
        git(top, &["checkout", "-qb", branch, "main"]);
        for file in files {
            fs::create_dir_all(top.join(file).parent().unwrap()).unwrap();
            fs::write(top.join(file), "stored\n").unwrap();
            git(top, &["add", file]);
        }
        git(top, &["commit", "-qm", branch]);
    }
    git(top, &["checkout", "-q", "main"]);
    dir
}

/// Every file and empty directory of the work tree.
fn files(top: &Path, below: &str, found: &mut Vec<String>) {
    let mut names: Vec<_> = fs::read_dir(top.join(below))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != ".git")
        .collect();
    names.sort();
    if names.is_empty() {
        found.push(format!("{below}/"));
    }
    for name in names {
        let path = format!("{below}{}{name}", if below.is_empty() { "" } else { "/" });
        if top.join(&path).is_dir() {
            files(top, &path, found);
        } else {
            let text = fs::read_to_string(top.join(&path)).unwrap();
            found.push(format!("{path}: {text}"));
        }
    }
}

type State = (String, Vec<String>);

/// Run `read-tree` with both programs, after `prepare` has changed a new repository. Exit code,
/// message, index and files have to be the same. A command that is refused changes nothing.
fn read_tree(start: &str, args: &[&str], prepare: &dyn Fn(&Path)) -> (Option<i32>, State) {
    let mut seen = Vec::new();
    for program in ["git", ARKS] {
        let dir = repository();
        let top = dir.path();
        prepare(top);
        let state = || {
            let mut found = Vec::new();
            files(top, "", &mut found);
            (git(top, &["ls-files", "-s"]), found)
        };
        let before = state();
        let mut all = vec!["read-tree"];
        all.extend(args);
        let out = run(program, &top.join(start), &all);
        let after = state();
        if !out.status.success() {
            assert_eq!(before, after, "{program} {all:?}");
        }
        let error = String::from_utf8(out.stderr).unwrap();
        seen.push((out.status.code(), error, after));
    }
    let ours = seen.pop().unwrap();
    assert_eq!(ours, seen[0], "read-tree {args:?} in {start:?}");
    (ours.0, ours.2)
}

fn put(top: &Path, name: &str) {
    fs::create_dir_all(top.join(name).parent().unwrap()).unwrap();
    fs::write(top.join(name), "mine\n").unwrap();
}

const MERGES: [&[&str]; 4] = [
    &["-m", "-u", "file"],
    &["-m", "-u", "HEAD", "file"],
    &["-m", "-u", "HEAD", "HEAD", "file"],
    &["-n", "-m", "-u", "HEAD", "file"],
];

#[test]
fn a_directory_with_an_untracked_file_stays() {
    for name in ["f/in", "f/below/in", "d/f/in"] {
        for args in MERGES {
            assert_eq!(read_tree("", args, &|top| put(top, name)).0, Some(128));
        }
        read_tree("", &["-m", "file"], &|top| put(top, name));
        read_tree("", &["-m", "-i", "file"], &|top| put(top, name));
        let (code, _) = read_tree("", &["--reset", "-u", "file"], &|top| put(top, name));
        assert_eq!(code, Some(0));
    }
}

#[test]
fn an_untracked_file_beside_a_tracked_one_stays() {
    let prepare = |top: &Path| {
        git(top, &["checkout", "-q", "inside"]);
        put(top, "f/in");
    };
    for args in [&["-m", "-u", "file"][..], &["-m", "-u", "HEAD", "file"]] {
        assert_eq!(read_tree("", args, &prepare).0, Some(128));
    }
}

#[test]
fn an_untracked_file_in_the_place_of_a_file_or_a_directory_stays() {
    for args in MERGES {
        assert_eq!(read_tree("", args, &|top| put(top, "f")).0, Some(128));
        assert_eq!(read_tree("", args, &|top| put(top, "d")).0, Some(128));
    }
    let args = &["--reset", "-u", "file"];
    assert_eq!(read_tree("", args, &|top| put(top, "f")).0, Some(0));
}

#[test]
fn an_ignored_file_and_an_empty_directory_give_way() {
    let ignored = |top: &Path| {
        put(top, "f/in");
        fs::write(top.join(".git/info/exclude"), "in\n").unwrap();
    };
    for args in &MERGES[..3] {
        assert_eq!(read_tree("", args, &ignored).0, Some(0));
        let file = |top: &Path| {
            put(top, "f");
            fs::write(top.join(".git/info/exclude"), "f\n").unwrap();
        };
        assert_eq!(read_tree("", args, &file).0, Some(0));
        let empty = |top: &Path| fs::create_dir_all(top.join("f/below")).unwrap();
        assert_eq!(read_tree("", args, &empty).0, Some(0));
    }
}

#[test]
#[cfg_attr(
    windows,
    ignore = "Windows does not remove a directory that a program stands in"
)]
fn the_start_directory_stays() {
    for prepare in [
        &(|top: &Path| put(top, "f/in")) as &dyn Fn(&Path),
        &|top| fs::create_dir(top.join("f")).unwrap(),
        &|top| {
            git(top, &["checkout", "-q", "inside"]);
            fs::write(top.join("f/x"), "edited\n").unwrap();
        },
    ] {
        let (code, _) = read_tree("f", &["--reset", "-u", "file"], prepare);
        assert_eq!(code, Some(128));
        read_tree("", &["--reset", "-u", "file"], prepare);
    }
    // The index has the file as well: the directory is in the way and goes.
    let known = |top: &Path| {
        git(top, &["read-tree", "file"]);
        put(top, "f/in");
    };
    let (code, _) = read_tree("f", &["--reset", "-u", "file"], &known);
    assert_eq!(code, Some(0));
}
