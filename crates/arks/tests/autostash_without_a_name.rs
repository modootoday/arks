//! The edits of `--autostash` without `user.name` and `user.email`: what ends a merge or a rebase
//! makes an entry of the stash all the same.
//!
//! Cite: <https://git-scm.com/docs/git-merge#Documentation/git-merge.txt---autostash>,
//! <https://git-scm.com/docs/git-rebase#Documentation/git-rebase.txt---quit>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// `side` adds a file, and it changes `a` as `main` does. An edit of `e` waits.
const SETUP: &str =
    "set -e; $P init -q -b main .; echo 1 > a; echo e > e; $P add a e; $P commit -qm base
$P checkout -q -b side; echo 2 > a; echo b > b; $P add a b; $P commit -qm side
$P checkout -q main; echo 3 > c; $P add c; $P commit -qm three; echo mine > e";

/// Exit status, and the two outputs in one text.
fn sh(dir: &Path, is_named: bool, script: &str) -> (Option<i32>, String) {
    let mut command = Command::new("sh");
    command
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", env!("CARGO_BIN_EXE_arks"))
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env_remove("EMAIL");
    for who in ["AUTHOR", "COMMITTER"] {
        for (what, value) in [("NAME", "n"), ("EMAIL", "n@example.invalid")] {
            let key = format!("GIT_{who}_{what}");
            if is_named {
                command.env(key, value);
            } else {
                command.env_remove(key);
            }
        }
    }
    let out = command.output().unwrap();
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

fn ok(dir: &Path, is_named: bool, script: &str) -> String {
    let (status, said) = sh(dir, is_named, script);
    assert_eq!(status, Some(0), "{script}: {said}");
    said
}

/// A repository in which `start` has stopped, and the edit waits.
fn stopped(start: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    ok(tmp.path(), true, SETUP);
    sh(tmp.path(), true, start);
    assert_ne!(std::fs::read(tmp.path().join("e")).unwrap(), b"mine\n");
    tmp
}

const STARTS: [&str; 2] = [
    "$P merge --autostash --no-commit side",
    "echo 4 > a; $P commit -qm four a; $P merge --autostash side",
];

const ENDS: [&str; 6] = [
    "reset -q --hard",
    "reset -q --merge",
    "merge --quit",
    "checkout -q -f",
    "checkout -q -f side",
    "checkout -b new",
];

/// The edit is the newest entry, and nothing else waits for it.
fn is_an_entry(dir: &Path, what: &str) {
    let note = dir.join(".git/MERGE_AUTOSTASH");
    assert!(!note.exists(), "{what}");
    let entry = ok(dir, true, "$P show stash@{0}:e");
    assert_eq!(entry, "mine\n", "{what}");
}

#[test]
fn what_ends_the_merge_makes_an_entry() {
    for start in STARTS {
        for end in ENDS {
            for is_named in [true, false] {
                let tmp = stopped(start);
                assert!(tmp.path().join(".git/MERGE_AUTOSTASH").is_file(), "{start}");
                ok(tmp.path(), is_named, &format!("$P {end}"));
                is_an_entry(tmp.path(), &format!("{start}, {end}, {is_named}"));
            }
        }
    }
}

/// `side` and `main` change `a` in two ways. After a `clash` the edit does not apply.
fn rebase(backend: &str, clash: &str) -> String {
    format!(
        "$P checkout -q -- e; {clash} echo 4 > a; $P commit -qam four; $P checkout -q side
echo mine > e; $P rebase {backend} --autostash main"
    )
}

#[test]
fn what_ends_the_rebase_makes_an_entry() {
    for backend in ["--merge", "--apply"] {
        for (end, clash) in [("--quit", ""), ("--skip", "echo other > e;")] {
            for is_named in [true, false] {
                let what = format!("{backend} {end} {is_named}");
                let tmp = stopped(&rebase(backend, clash));
                let dir = tmp.path();
                let (status, said) = sh(dir, is_named, &format!("$P rebase {end}"));
                if status != Some(0) && !is_named && backend == "--apply" {
                    // git asks for a name before it goes on. The edit still waits.
                    let edit = "$P show $(cat .git/rebase-apply/autostash):e";
                    assert_eq!(ok(dir, true, edit), "mine\n", "{what}: {said}");
                    continue;
                }
                assert_eq!(status, Some(0), "{what}: {said}");
                is_an_entry(dir, &what);
            }
        }
    }
}

/// Only what is not set is filled in.
#[test]
fn a_name_that_is_set_stays() {
    let tmp = stopped(STARTS[0]);
    let dir = tmp.path();
    ok(dir, false, "GIT_COMMITTER_NAME=mine $P reset -q --hard");
    is_an_entry(dir, "a name only");
    let who = ok(dir, true, "$P log -g -1 --format=%gn refs/stash");
    assert_eq!(who, "mine\n");
}
