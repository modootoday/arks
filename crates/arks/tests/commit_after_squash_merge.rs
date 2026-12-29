//! The commit after `merge --squash` gets the message that the merge has left.
//!
//! `SQUASH_MSG` holds it, and what a conflict adds is in `MERGE_MSG`. A commit or a
//! reset ends both. Git behaviour:
//! <https://git-scm.com/docs/git-merge#Documentation/git-merge.txt---squash>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const SETUP: &str = "set -e; git init -q -b main .; echo 0 > f; git add f; git commit -qm base
git checkout -q -b clean; echo c > c; git add c; git commit -qm clean -m '# with a hash'
git checkout -q -b conflict main; echo x > f; git commit -qam conflict
git checkout -q main; [ $S = ahead ] && git branch -q ahead clean || { echo o > f; git commit -qam ours; }";

/// Exit status, standard output and standard error.
type Said = (Option<i32>, String, String);

fn sh(dir: &Path, program: &str, side: &str, script: &str) -> Said {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
        .env("S", side)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn stock_git() -> bool {
    let there = Command::new("git").arg("--version").output().is_ok();
    if !there {
        eprintln!("stock git not installed; skipped");
    }
    there
}

/// The exit status of `end` after a squash of `side`, the last message, and which
/// messages wait.
fn run(program: &str, side: &str, end: &str) -> (Option<i32>, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(dir, "git", side, SETUP);
    assert_eq!(code, Some(0), "{err}");
    let merge = "$P merge -q --squash $S; echo r > f; git add f";
    sh(dir, program, side, merge);
    let (code, ..) = sh(dir, program, side, end);
    let state = "git log -1 --format=%B; git status --porcelain; ls .git | grep _MSG";
    (code, sh(dir, "git", side, state).1)
}

#[test]
fn the_message_of_a_squash_as_git() {
    if !stock_git() {
        return;
    }
    for side in ["clean", "conflict", "ahead"] {
        for end in [
            "$P commit -q",
            "$P commit -q --no-edit",
            "$P commit -q -a",
            "$P commit -qm own",
            "$P commit -q --amend --no-edit",
            "GIT_EDITOR=false $P commit -q",
            "GIT_EDITOR='echo typed >' $P commit -q",
            "$P reset -q --hard",
            "$P reset -q",
            "$P reset -q --soft HEAD",
            "$P commit -qm own; echo 9 > f; $P commit -qa",
        ] {
            assert_eq!(run("git", side, end), run(ARKS, side, end), "{side}; {end}");
        }
    }
}

/// The same with fixed values, for a run without git.
#[test]
fn the_message_of_a_squash_is_used() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let script = format!(
        "{}\n$P merge -q --squash clean; $P commit -q; $P log -1 --format=%B; ls .git",
        SETUP.replace("git ", "$P ")
    );
    let (code, out, err) = sh(dir, ARKS, "clean", &script);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.starts_with("Squash commit -- not updating HEAD\nSquashed commit of the following:\n"),
        "{out}"
    );
    assert!(!out.contains("SQUASH_MSG"), "{out}");
}
