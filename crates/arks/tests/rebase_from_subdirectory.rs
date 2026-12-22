//! A rebase started in a directory that the new base does not have.
//!
//! Git behaviour: git-rebase(1) <https://git-scm.com/docs/git-rebase>. Every
//! case runs with stock git as well.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// `main` has no `s`. The commits of `topic` make it, change it, and change a
/// file at the top.
const SETUP: &str = "set -e; git init -q -b main .; echo 0 > z; git add .; git commit -qm zero
git checkout -q -b topic; mkdir -p s/u; echo 1 > s/u/f; git add .; git commit -qm one
echo 2 > s/u/f; git commit -qam two; echo 3 > top; git add .; git commit -qm three
git checkout -q main; echo m > m; git add m; git commit -qm m; git checkout -q topic";

const STATE: &str = "cat s/u/f top; ls; git status --porcelain
git log --format='%s|%b'; ls .git | grep rebase";

const STARTS: &[&str] = &[
    "--root",
    "--root -f",
    "--root -i",
    "--root -s ort",
    "main",
    "-i main",
    "--apply main",
    "--root --onto main",
    "--apply --root --onto main",
];

fn sh(dir: &Path, program: &str, script: &str) -> (Option<i32>, String) {
    let out = Command::new("sh")
        .args(["-c", &format!("exec 2>&1\n{script}")])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

fn run(program: &str, options: &str) -> (Option<i32>, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let (code, text) = sh(tmp.path(), "git", SETUP);
    assert_eq!(code, Some(0), "{text}");
    let below = tmp.path().join("s/u");
    let (code, text) = sh(&below, program, &format!("$P rebase {options}"));
    (code, text, sh(tmp.path(), program, STATE).1)
}

#[test]
fn every_backend_finishes() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for options in STARTS {
        let git = run("git", options);
        let arks = run(env!("CARGO_BIN_EXE_arks"), options);
        assert_eq!(arks.0, Some(0), "{options}: {}", arks.1);
        assert_eq!((arks.0, arks.2), (git.0, git.2), "{options}: {}", arks.1);
    }
}
