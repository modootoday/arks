//! `<rev>:<path>` and `:<path>` from a directory of the work tree, dots that are no range, and
//! what is read from standard input one line at a time.
//!
//! Cite: <https://git-scm.com/docs/gitrevisions> ("A path starting with ./ or ../ is relative to
//! the current working directory"), <https://git-scm.com/docs/git-cat-file> (`--batch`,
//! `--buffer`) and <https://git-scm.com/docs/git-rev-parse> (`--symbolic-full-name`). Every row
//! was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

fn arks(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com")
            .env(format!("GIT_{who}_DATE"), "1000000000 +0000");
    }
    command
}

fn run(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = arks(dir, args).output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn stdout(dir: &Path, args: &[&str]) -> String {
    let (code, out, err) = run(dir, args);
    assert_eq!(code, Some(0), "{args:?}: {err}");
    out
}

/// The commit `one..two` with the file `a`, then `n` with the files `top` and `d/in`.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    stdout(at, &["init", "-q", "-b", "main"]);
    stdout(at, &["config", "core.autocrlf", "false"]);
    fs::write(at.join("a"), "a\n").unwrap();
    stdout(at, &["add", "a"]);
    stdout(at, &["commit", "-qm", "one..two"]);
    fs::create_dir(at.join("d")).unwrap();
    fs::write(at.join("top"), "top\n").unwrap();
    fs::write(at.join("d/in"), "in\n").unwrap();
    stdout(at, &["add", "top", "d"]);
    stdout(at, &["commit", "-qm", "n"]);
    dir
}

#[test]
fn a_path_with_dots_starts_at_the_current_directory() {
    let dir = repository();
    let below = dir.path().join("d");
    for (name, content) in [
        ("HEAD:./in", "in\n"),
        ("HEAD:../top", "top\n"),
        ("HEAD:d/in", "in\n"),
        (":./in", "in\n"),
        (":../top", "top\n"),
        (":0:../top", "top\n"),
    ] {
        assert_eq!(stdout(&below, &["show", name]), content, "show {name}");
        let oid = stdout(&below, &["rev-parse", name]);
        assert_eq!(stdout(&below, &["cat-file", "-p", oid.trim()]), content);
    }
    let tree = stdout(dir.path(), &["rev-parse", "HEAD:d"]);
    assert_eq!(stdout(&below, &["rev-parse", "HEAD:./"]), tree);
}

#[test]
fn a_path_that_is_not_there_is_named() {
    let dir = repository();
    let below = dir.path().join("d");
    fs::write(below.join("new"), "").unwrap();
    for (name, text) in [
        ("HEAD:./nope", "path 'd/nope' does not exist in 'HEAD'"),
        ("HEAD:nope", "path 'nope' does not exist in 'HEAD'"),
        (
            "HEAD:in",
            "path 'd/in' exists, but not 'in'\nhint: Did you mean 'HEAD:d/in' aka 'HEAD:./in'?",
        ),
        (
            "HEAD:./new",
            "path 'd/new' exists on disk, but not in 'HEAD'",
        ),
        ("no:./in", "invalid object name 'no'."),
    ] {
        let (code, out, err) = run(&below, &["show", name]);
        assert_eq!((code, out.as_str()), (Some(128), ""), "{name}");
        assert_eq!(err, format!("fatal: {text}\n"), "{name}");
    }
    let (code, _, err) = run(&below, &["show", "HEAD:../../x"]);
    assert_eq!(code, Some(128));
    assert!(err.contains("is outside repository at"), "{err}");
}

#[test]
fn dots_of_a_search_or_a_path_are_no_range() {
    let dir = repository();
    let at = dir.path();
    let first = stdout(at, &["rev-parse", "HEAD~1"]);
    for name in [":/one..two", "HEAD^{/one..two}"] {
        assert_eq!(stdout(at, &["rev-parse", name]), first, "{name}");
        let log = stdout(at, &["log", "--format=%s", name]);
        assert_eq!(log, "one..two\n", "{name}");
    }
    // `cat-file` takes no search from the command line.
    let found = arks(at, &["cat-file", "-t", ":/one..two"])
        .output()
        .unwrap();
    assert_eq!(found.status.code(), Some(128));
    assert_eq!(stdout(at, &["log", "--format=%s", "HEAD~1..HEAD"]), "n\n");
    assert_eq!(stdout(at, &["log", "--format=%s", "HEAD~1.."]), "n\n");
}

#[test]
fn two_contents_are_compared_under_their_paths() {
    let dir = repository();
    let below = dir.path().join("d");
    let (top, a) = ("HEAD:../top", "HEAD:../a");
    let (code, out, _) = run(&below, &["diff", top, a]);
    let head = "diff --git a/top b/a\nindex bf1a1fd..7898192 100644\n--- a/top\n+++ b/a\n";
    assert_eq!(out, format!("{head}@@ -1 +1 @@\n-top\n+a\n"));
    assert_eq!(code, Some(0));
    assert_eq!(run(&below, &["diff", "--quiet", top, a]).0, Some(1));
    assert_eq!(run(&below, &["diff", "--exit-code", top, top]).0, Some(0));
    assert_eq!(stdout(&below, &["diff", "--name-only", top, a]), "a\n");
    // Against a file of the work tree.
    fs::write(dir.path().join("top"), "new\n").unwrap();
    let names = stdout(dir.path(), &["diff", "--numstat", "HEAD:a", "--", "top"]);
    assert_eq!(names, "1\t1\ta => top\n");
    let (code, _, err) = run(dir.path(), &["diff", "HEAD:a", "--", "d"]);
    assert_eq!(code, Some(128));
    assert_eq!(err, "fatal: 'd': not a regular file or symlink\n");
    let (code, _, err) = run(dir.path(), &["diff", "HEAD:a", "HEAD:top", "HEAD:d/in"]);
    assert_eq!(code, Some(128));
    assert_eq!(err, "fatal: more than two blobs given: 'HEAD:d/in'\n");
    assert_eq!(run(dir.path(), &["diff", "HEAD:a", "HEAD"]).0, Some(129));
}

#[test]
fn a_detached_head_is_its_own_full_name() {
    let dir = repository();
    let full = ["rev-parse", "--symbolic-full-name", "HEAD"];
    assert_eq!(stdout(dir.path(), &full), "refs/heads/main\n");
    stdout(dir.path(), &["checkout", "-q", "--detach"]);
    assert_eq!(stdout(dir.path(), &full), "HEAD\n");
}

/// Every line is asked only after the answer to the one before has been read.
#[test]
fn a_batch_answers_before_it_reads_on() {
    let dir = repository();
    for (option, asked) in [
        ("--batch-check", ["HEAD:a", "HEAD:top"]),
        ("--batch-command", ["info HEAD:a", "info HEAD:top"]),
    ] {
        let mut child = arks(dir.path(), &["cat-file", option])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        for (line, size) in asked.iter().zip([2, 4]) {
            writeln!(input, "{line}").unwrap();
            input.flush().unwrap();
            let mut answer = String::new();
            output.read_line(&mut answer).unwrap();
            assert!(answer.ends_with(&format!(" blob {size}\n")), "{answer}");
        }
        drop(input);
        assert!(child.wait().unwrap().success());
    }
}

#[test]
fn a_name_with_the_words_of_an_error_is_a_name() {
    let dir = repository();
    let at = dir.path();
    for name in ["relative path", "outside repository"] {
        fs::write(at.join(name), "").unwrap();
        assert_eq!(stdout(at, &["rev-parse", name]), format!("{name}\n"));
        // The word is printed before the error too.
        let (code, out, _) = run(&at.join("d"), &["rev-parse", name]);
        assert_eq!((code, out), (Some(128), format!("{name}\n")));
        let entry = format!("HEAD:{name}");
        let (code, out, _) = run(at, &["rev-parse", &entry]);
        assert_eq!((code, out), (Some(128), format!("{entry}\n")));
    }
    let (code, out, _) = run(at, &["rev-parse", "HEAD:../x"]);
    assert_eq!((code, out.as_str()), (Some(128), ""));
}

#[test]
fn cat_file_names_the_path_without_a_hint() {
    let dir = repository();
    let below = dir.path().join("d");
    let (code, _, err) = run(&below, &["cat-file", "-t", "HEAD:in"]);
    assert_eq!(code, Some(128));
    assert_eq!(err, "fatal: path 'in' does not exist in 'HEAD'\n");
    #[cfg(unix)]
    {
        let name = "a\nhint: b";
        fs::write(dir.path().join(name), "").unwrap();
        let (_, _, err) = run(dir.path(), &["cat-file", "-t", &format!("HEAD:{name}")]);
        let text = format!("fatal: path '{name}' exists on disk, but not in 'HEAD'\n");
        assert_eq!(err, text);
    }
}
