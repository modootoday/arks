//! What `--autostash` of rebase, merge and pull sets aside is no entry of the stash: `refs/stash`
//! and its log stay as they are, unless the edits do not apply at the end.
//! Cite: `--autostash` in <https://git-scm.com/docs/git-rebase>,
//! <https://git-scm.com/docs/git-merge> and <https://git-scm.com/docs/git-pull>. The states are
//! those that git 2.43.0 and 2.56.1 leave.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `side` is checked out and has a commit of its own; `main` has changed `f`. The stash has one
/// entry, made by git.
const SETUP: &str = "set -e; git init -q -b main .; git config core.filesRefLockTimeout 0
echo 1 > f; echo 1 > h; echo 1 > s; git add .; git commit -qm 1; git branch side; git branch third
echo 2 > f; git commit -qam 2; git checkout -q side; echo 3 > h; git commit -qam 3
echo old > s; git stash push -q -m old";

const COMMANDS: &[&str] = &[
    "rebase --autostash main",
    "rebase --autostash --apply main",
    "rebase --autostash main third",
    "merge --autostash --no-edit main",
    "pull --autostash --rebase . main",
    "pull --autostash --no-rebase --no-edit . main",
];

const LOCK: &str = ".git/refs/stash.lock";

fn sh(dir: &Path, script: &str) -> (Option<i32>, String) {
    let mut command = Command::new("sh");
    command
        .args(["-c", &format!("exec 2>&1\n{script}")])
        .current_dir(dir)
        .env("P", ARKS)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git");
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "n");
        command.env(format!("GIT_{who}_EMAIL"), "n@example.invalid");
    }
    let out = command.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

fn ok(dir: &Path, script: &str) -> String {
    let (code, text) = sh(dir, script);
    assert_eq!(code, Some(0), "{script}: {text}");
    text
}

fn repository(edit: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    ok(dir.path(), SETUP);
    ok(dir.path(), edit);
    dir
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap()
}

/// The names of the entries, and what names them.
fn stash(dir: &Path) -> (String, String) {
    let list = ok(dir, "git stash list --format=%gs | sed 's/.*: //'");
    (
        list,
        read(dir, ".git/refs/stash") + &read(dir, ".git/logs/refs/stash"),
    )
}

#[test]
fn edits_that_apply_never_touch_the_stash() {
    for command in COMMANDS.iter().chain(&["rebase --autostash side side"]) {
        for lock in ["", LOCK, ".git/logs/refs/stash.lock"] {
            let dir = repository("echo edit > s");
            let r = dir.path();
            let before = stash(r);
            if !lock.is_empty() {
                std::fs::write(r.join(lock), "").unwrap();
            }
            let said = ok(r, &format!("$P {command}"));
            assert!(said.contains("Applied autostash."), "{command}: {said}");
            assert_eq!(stash(r), before, "{command}");
            assert_eq!(read(r, "s"), "edit\n", "{command}");
            assert_eq!(ok(r, "ls .git | grep -i -e rebase -e auto; :"), "");
        }
    }
}

#[test]
fn edits_that_do_not_apply_become_an_entry() {
    for command in COMMANDS {
        for locked in [false, true] {
            let dir = repository("echo edit > f");
            let r = dir.path();
            let before = stash(r);
            if locked {
                std::fs::write(r.join(LOCK), "").unwrap();
            }
            let said = ok(r, &format!("$P {command}"));
            assert!(read(r, "f").starts_with("<<<<<<< "), "{command}: {said}");
            if locked {
                assert!(said.contains("error: cannot store "), "{command}: {said}");
                assert_eq!(stash(r), before, "{command}");
                let id = said.split("cannot store ").nth(1).unwrap();
                let id = id.lines().next().unwrap();
                assert_eq!(ok(r, &format!("git show {id}:f")), "edit\n");
            } else {
                assert_eq!(stash(r).0, "autostash\nold\n", "{command}");
                assert_eq!(ok(r, "git show stash@{0}:f"), "edit\n");
            }
            assert_eq!(ok(r, "ls .git | grep -i -e rebase -e auto; :"), "");
        }
    }
}

/// A process that is killed leaves the edits where `rebase --abort` finds them.
#[test]
fn edits_survive_a_killed_process() {
    for command in [
        "rebase --autostash main",
        "pull --autostash --rebase . main",
    ] {
        for abort in ["$P", "git"] {
            let dir = repository("echo edit > s; git rev-parse side > side");
            let r = dir.path();
            let before = stash(r);
            let hook = "mkdir -p .git/hooks; cd .git/hooks
printf '#!/bin/sh\nkill -9 $PPID\n' > post-checkout; chmod +x post-checkout";
            ok(r, hook);
            let (code, said) = sh(r, &format!("$P {command}"));
            assert_ne!(code, Some(0), "{command}: {said}");
            assert_eq!(read(r, "s"), "1\n");
            ok(r, "rm .git/hooks/post-checkout");
            ok(r, &format!("{abort} rebase --abort"));
            assert_eq!(read(r, "s"), "edit\n", "{command}");
            assert_eq!(ok(r, "git rev-parse HEAD"), read(r, "side"));
            assert_eq!(ok(r, "git symbolic-ref HEAD"), "refs/heads/side\n");
            assert_eq!(stash(r), before);
        }
    }
}

/// What a killed `pull --rebase` had still to do is done by `rebase --continue`.
#[test]
fn a_killed_pull_can_go_on() {
    let dir = repository("echo edit > s");
    let r = dir.path();
    let hook = "mkdir -p .git/hooks; cd .git/hooks
printf '#!/bin/sh\nkill -9 $PPID\n' > post-checkout; chmod +x post-checkout";
    ok(r, hook);
    sh(r, "$P pull --autostash --rebase . main");
    ok(r, "rm .git/hooks/post-checkout");
    ok(r, "$P rebase --continue");
    assert_eq!(ok(r, "git log --format=%s side"), "3\n2\n1\n");
    assert_eq!(read(r, "s"), "edit\n");
    assert_eq!(stash(r).0, "old\n");
}
