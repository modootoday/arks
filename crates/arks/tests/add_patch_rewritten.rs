//! `add -p` compares two texts with the one line comparison that `diff` has (#1439): what it
//! offers, and what it stages, is as in git. The old comparison kept every step of its search.
//! Cite: <https://git-scm.com/docs/git-add> (`--patch`).

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn run(program: &str, dir: &Path, answers: &str, args: &[&str]) -> String {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // A program that asks less than expected has gone already.
    let _ = child.stdin.take().unwrap().write_all(answers.as_bytes());
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// What is offered for `new` in the place of `old`, and the text that is staged then.
fn result(program: &str, old: &str, new: &str, answers: &str) -> (String, String) {
    let dir = TempDir::new().unwrap();
    let git = |args: &[&str]| run("git", dir.path(), "", args);
    git(&["init", "-q"]);
    git(&["config", "core.autocrlf", "false"]);
    fs::write(dir.path().join("f"), old).unwrap();
    git(&["add", "f"]);
    fs::write(dir.path().join("f"), new).unwrap();
    let shown = run(program, dir.path(), answers, &["add", "-p"]);
    // Which answers are offered (`[y,n,...,?]`) differs between git 2.43 and 2.56.
    let shown: Vec<&str> = shown
        .split("[y,n,")
        .map(|part| match part.split_once("?]? ") {
            Some((_, rest)) => rest,
            None => part,
        })
        .collect();
    let shown = shown.join("[y,n]? ");
    (shown, git(&["cat-file", "blob", ":f"]))
}

#[test]
fn the_same_hunks_are_offered_and_staged() {
    let lines = |word: &str| -> String { (1..3000).map(|n| format!("{word} {n}\n")).collect() };
    let mixed = |every: usize| -> String {
        (1..3000)
            .map(|n| match n % every {
                0 => format!("new {n}\n"),
                _ => format!("old {n}\n"),
            })
            .collect()
    };
    let first = |text: String| format!("first\n{text}");
    for (old, new) in [
        (first(lines("old")), first(lines("new"))),
        (first(lines("old")), first(mixed(3))),
        (first(lines("old")), first(mixed(40))),
        ("a\nb\na\nb\nc\n".into(), "b\na\nc\nb\n".into()),
        ("a\nb".into(), "a\nc".into()),
    ] {
        for answers in ["y\n".repeat(200), "y\nn\n".repeat(100)] {
            let as_git = result("git", &old, &new, &answers);
            let ours = result(env!("CARGO_BIN_EXE_arks"), &old, &new, &answers);
            assert!(ours == as_git, "{} bytes, {} bytes", old.len(), new.len());
        }
    }
}
