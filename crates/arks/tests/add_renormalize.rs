//! `add --renormalize` beside `add -u` while files are in conflict: exit code, index and files have
//! to be the same with git.
//!
//! Cite: <https://git-scm.com/docs/git-add> (`--renormalize`, `-u`, `-A`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

/// Changed by both, added by both, deleted by `main`, deleted by the other branch.
const CONFLICTS: [&str; 4] = ["both", "d/added", "d/no-main", "d/no-side"];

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
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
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

fn commit(top: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        fs::create_dir_all(top.join(name).parent().unwrap()).unwrap();
        fs::write(top.join(name), text).unwrap();
    }
    git(top, &["add", "-A"]);
    git(top, &["commit", "-qm", "files"]);
}

/// A merge that has stopped, an edit of `clean`, and `crlf`, staged before it became text.
fn conflicts() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    let first = ["both", "d/no-main", "d/no-side", "clean"].map(|name| (name, "first\n"));
    commit(top, &first);
    commit(top, &[("crlf", "one\r\ntwo\r\n")]);
    git(top, &["checkout", "-qb", "side"]);
    git(top, &["rm", "-q", "d/no-side"]);
    commit(
        top,
        &["both", "d/added", "d/no-main"].map(|name| (name, "side\n")),
    );
    git(top, &["checkout", "-q", "main"]);
    git(top, &["rm", "-q", "d/no-main"]);
    commit(
        top,
        &["both", "d/added", "d/no-side"].map(|name| (name, "main\n")),
    );
    assert_eq!(run("git", top, &["merge", "side"]).status.code(), Some(1));
    fs::write(top.join(".git/info/attributes"), "crlf text\n").unwrap();
    // Another time than in the index, so that every program reads the file.
    let crlf = fs::File::options().write(true).open(top.join("crlf"));
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    crlf.unwrap().set_modified(time).unwrap();
    fs::write(top.join("clean"), "edited\n").unwrap();
    fs::write(top.join("new"), "new\n").unwrap();
    dir
}

/// The paths that are in conflict after the command.
fn add(args: &[&str], prepare: fn(&Path)) -> usize {
    let mut seen = Vec::new();
    for program in ["git", env!("CARGO_BIN_EXE_arks")] {
        let dir = conflicts();
        let top = dir.path();
        prepare(top);
        let out = run(program, top, &[&["add"], args].concat());
        let texts = CONFLICTS.map(|name| fs::read_to_string(top.join(name)).ok());
        seen.push((out.status.code(), git(top, &["ls-files", "-s"]), texts));
    }
    assert_eq!(seen[1], seen[0], "add {args:?}");
    let staged = &seen[1].1;
    let is_unmerged = |name: &&str| staged.contains(&format!(" 2\t{name}\n"));
    let is_theirs = |name: &&str| staged.contains(&format!(" 3\t{name}\n"));
    let left = CONFLICTS
        .iter()
        .filter(|name| is_unmerged(name) || is_theirs(name));
    left.count()
}

fn delete(top: &Path) {
    for name in CONFLICTS {
        fs::remove_file(top.join(name)).unwrap();
    }
}

#[test]
fn renormalize_leaves_every_conflict() {
    for args in [
        &["--renormalize", "."][..],
        &["--renormalize", "both"],
        &["--renormalize", "d", "clean"],
        &["--renormalize", "d/no-main", "d/no-side"],
        &["--renormalize", "-u"],
        &["--renormalize", "-A"],
        &["--renormalize", "-n", "."],
    ] {
        assert_eq!(add(args, |_| {}), 4, "{args:?}");
        assert_eq!(add(args, delete), 4, "{args:?} without the files");
    }
}

#[test]
fn renormalize_without_a_path_changes_nothing() {
    assert_eq!(add(&["--renormalize"], |_| {}), 4);
}

#[test]
fn renormalize_ends_before_anything_is_staged() {
    let prepare = |top: &Path| fs::remove_file(top.join("clean")).unwrap();
    for args in [
        &["--renormalize", "."][..],
        &["--renormalize", "crlf", "clean"],
    ] {
        assert_eq!(add(args, prepare), 4, "{args:?}");
    }
}

#[test]
fn renormalize_beside_a_directory() {
    let empty = |top: &Path| {
        fs::remove_file(top.join("clean")).unwrap();
        fs::create_dir(top.join("clean")).unwrap();
    };
    let unborn = |top: &Path| {
        fs::remove_file(top.join("clean")).unwrap();
        git(top, &["init", "-q", "clean"]);
    };
    let repository = |top: &Path| {
        fs::remove_file(top.join("clean")).unwrap();
        git(top, &["init", "-q", "clean"]);
        let commit = ["commit", "-q", "--allow-empty", "-m", "one"];
        git(&top.join("clean"), &commit);
    };
    for prepare in [empty as fn(&Path), unborn, repository] {
        for args in [&["--renormalize", "."][..], &["--renormalize", "-n", "."]] {
            assert_eq!(add(args, prepare), 4, "{args:?}");
        }
    }
}

#[test]
fn other_forms_take_the_files_as_resolved() {
    for args in [&["-u"][..], &["-A"], &["-u", "."]] {
        assert_eq!(add(args, |_| {}), 0, "{args:?}");
        assert_eq!(add(args, delete), 0, "{args:?} without the files");
    }
    assert_eq!(add(&["-u", "both"], delete), 3);
}
