//! `checkout-index --stage=<n> -a` writes only the paths that have that stage (#1376).

#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn sh(dir: &Path, program: &str, script: &str) -> Output {
    Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .env("P", program)
        .env("HOME", dir)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap()
}

/// Exit status and state after `command`, in a new directory that git prepared.
fn result(program: &str, setup: &str, command: &str, state: &str) -> (Option<i32>, String) {
    let tmp = TempDir::new().unwrap();
    let made = sh(tmp.path(), "git", &format!("set -e\n{setup}"));
    assert!(made.status.success(), "{setup}: {made:?}");
    let ran = sh(tmp.path(), program, &format!("cd r && \"$P\" {command}"));
    let after = sh(tmp.path(), "git", &format!("cd r\n{state}"));
    let text = String::from_utf8_lossy(&after.stdout).into_owned();
    (ran.status.code(), text)
}

/// arks ends and leaves the repository as git does. Returned is git's result.
fn as_git(setup: &str, command: &str, state: &str) -> (Option<i32>, String) {
    let git = result("git", setup, command, state);
    let arks = result(env!("CARGO_BIN_EXE_arks"), setup, command, state);
    assert_eq!(arks, git, "{command}\n{setup}");
    git
}

const SETUP: &str = "git init -q -b main r; cd r; echo 1 > f; echo 1 > g; git add .; git commit -qm one
git checkout -q -b s; echo 2 > f; git commit -qam two; git checkout -q main; echo 3 > f; git commit -qam three
git merge -q s > /dev/null || :; echo mine > g";

#[test]
fn a_path_without_the_stage_is_left_alone() {
    for command in [
        "checkout-index -f --stage=1 -a",
        "checkout-index -f --stage=2 -a",
        "checkout-index -f --stage=3 -a",
        "checkout-index -q --stage=2 -a",
        "checkout-index --stage=3 --prefix=out/ -a",
        "checkout-index -f --stage=2 f g",
        "checkout-index -f -a",
    ] {
        let state = "for i in f g out/f out/g; do [ ! -f $i ] || { echo $i; cat $i; }; done";
        let (_, after) = as_git(SETUP, command, state);
        let edit_stays = command != "checkout-index -f -a";
        assert_eq!(after.contains("g\nmine"), edit_stays, "{command}");
    }
}
