//! `reset -- <path>` reads its paths from the current directory, as git does.
//!
//! Cite: <https://git-scm.com/docs/git-reset>, <https://git-scm.com/docs/gitglossary>
//! ("pathspec").

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const FILES: [&str; 6] = ["a", "x.c", "d/f", "d/g.c", "d/s/h", "e/a"];

fn run(program: &str, dir: &Path, args: &[&str], input: &str) -> Output {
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
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A program that refuses its options does not read the input.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args, "");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn write_all(top: &Path, text: &str) {
    for name in FILES {
        fs::create_dir_all(top.join(name).parent().unwrap()).unwrap();
        fs::write(top.join(name), text).unwrap();
    }
    git(top, &["add", "."]);
}

/// Two commits, and a staged change of every file and of the new file `new`.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    for text in ["one\n", "two\n"] {
        write_all(top, text);
        git(top, &["commit", "-qm", text]);
    }
    fs::write(top.join("new"), "new\n").unwrap();
    write_all(top, "three\n");
    dir
}

/// Run `reset` with `args` in `start`, with both programs in the same repository. The exit
/// code, the output and the index have to be the same. Returns the exit code and what is
/// staged after it.
fn reset(start: &str, args: &[&str], input: &str) -> (Option<i32>, String) {
    let dir = repository();
    let top = dir.path();
    let index = top.join(".git/index");
    let before = fs::read(&index).unwrap();
    let mut args_of = vec!["reset"];
    args_of.extend(args);
    let mut seen = Vec::new();
    for program in ["git", ARKS] {
        fs::write(&index, &before).unwrap();
        let out = run(program, &top.join(start), &args_of, input);
        let staged = git(top, &["diff", "--cached", "--name-only"]);
        seen.push((
            out.status.code(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
            git(top, &["ls-files", "-s"]),
            staged,
        ));
    }
    let ours = seen.pop().unwrap();
    assert_eq!(ours, seen[0], "reset {args:?} in {start:?}");
    (ours.0, ours.4)
}

#[test]
fn a_path_counts_from_the_current_directory() {
    for (start, path, unstaged) in [
        ("d", "../a", "a"),
        ("d", "./f", "d/f"),
        ("d", "f", "d/f"),
        ("d", "../new", "new"),
        ("d", "s/../f", "d/f"),
        ("d/s", "../f", "d/f"),
        ("d/s", "../../a", "a"),
        ("", "d/../a", "a"),
        ("", "./a", "a"),
    ] {
        for before in [&["-q", "--"][..], &["--"], &["-q", "HEAD", "--"]] {
            let args = [before, &[path]].concat();
            let (code, staged) = reset(start, &args, "");
            assert_eq!(code, Some(0));
            assert!(
                staged.lines().all(|name| name != unstaged),
                "{staged} after {args:?} in {start:?}"
            );
        }
    }
}

#[test]
fn a_directory_stands_for_what_is_below_it() {
    assert_eq!(reset("d", &["-q", "--", ".."], "").1, "");
    for (start, path) in [("d", "../e"), ("d", "../d"), ("d", "."), ("d/s", "../")] {
        reset(start, &["--", path], "");
    }
}

#[test]
fn a_path_outside_of_the_work_tree_is_refused() {
    let all = reset("d", &["-q", "--", "no-such-file"], "").1;
    for (start, path) in [("", "../a"), ("d", "../../a"), ("d/s", "../../../d/f")] {
        let (code, staged) = reset(start, &["-q", "--", path], "");
        assert_eq!((code, &staged), (Some(128), &all), "{path} in {start:?}");
        reset(start, &["-q", "--", ".", path], "");
    }
}

#[test]
fn a_mode_takes_no_paths() {
    for mode in ["--soft", "--hard", "--merge", "--keep"] {
        for path in ["../a", "../../a"] {
            assert_eq!(reset("d", &[mode, "--", path], "").0, Some(128));
        }
    }
}

#[test]
fn patterns_and_magic_are_read_as_in_the_other_commands() {
    for path in [
        "../*.c",
        "*.c",
        ":/a",
        ":(top)a",
        ":/",
        ":(literal)../*.c",
        ":!f",
    ] {
        reset("d", &["-q", "--", path], "");
    }
    reset("d", &["-q", "--", "..", ":!../e"], "");
}

#[test]
fn paths_from_a_file_and_of_another_commit() {
    reset("d", &["-q", "--pathspec-from-file=-"], "../a\n./f\n");
    reset("d", &["-q", "HEAD~1", "--", "../a", "./f"], "");
    reset("d", &["-q", "-N", "--", "../new"], "");
}
