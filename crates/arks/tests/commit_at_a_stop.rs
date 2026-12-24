//! `commit` at a `cherry-pick`, `revert`, `merge` or `rebase` that has stopped.
//!
//! A pick keeps the author and the date of the commit it takes, also when the user
//! makes the commit. Git behaviour: <https://git-scm.com/docs/git-commit>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const SETUP: &str =
    "set -e; git init -q -b main .; echo 0 > f; echo 0 > g; git add f g; git commit -qm base
git checkout -q -b side; echo s > f
git commit -qam 'side subject' -m body --author='A <a@example.invalid>' --date='1600000000 +0000'
git checkout -q main; echo m > f; git commit -qam ours";

const STOPS: &[&str] = &[
    "$P cherry-pick side",
    "$P cherry-pick -x side",
    "$P revert --no-edit side",
    "$P merge side",
    "git checkout -q side; $P rebase main",
];

const COMMITS: &[&str] = &[
    "$P commit",
    "$P commit --no-edit",
    "$P commit -m own",
    "$P commit -a",
    "$P commit -am own",
    "$P commit --no-edit --author='B <b@example.invalid>'",
    "$P commit --no-edit --date='1500000000 +0000'",
    "$P commit --no-edit --reset-author",
    "$P commit -C main",
    "$P commit --amend --no-edit",
    "GIT_EDITOR='echo typed >' $P commit",
    "GIT_EDITOR=false $P commit",
];

const STATE: &str = "git log -1 --format='%an <%ae> %at %cn%n%B'; git log -1 -g --format=%gs
git status --porcelain; ls .git | grep -E '^(CHERRY|REVERT|MERGE|REBASE)_'";

/// Exit status, standard output and standard error.
type Said = (Option<i32>, String, String);

fn sh(dir: &Path, program: &str, script: &str) -> Said {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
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

/// The exit status of `commit` at `stop`, and what is there afterwards.
fn run(program: &str, stop: &str, commit: &str) -> (Option<i32>, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(dir, "git", SETUP);
    assert_eq!(code, Some(0), "{err}");
    let (code, ..) = sh(dir, program, stop);
    assert_eq!(code, Some(1), "{program} {stop}");
    let (code, ..) = sh(dir, program, &format!("echo r > f; git add f; {commit}"));
    (code, sh(dir, "git", STATE).1)
}

#[test]
fn a_commit_at_a_stop_as_git() {
    if !stock_git() {
        return;
    }
    let mut wrong = String::new();
    for stop in STOPS {
        for commit in COMMITS {
            let (git, arks) = (run("git", stop, commit), run(ARKS, stop, commit));
            if git != arks {
                wrong += &format!("== {stop}; {commit}\ngit {git:?}\narks {arks:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A stopped rebase and a cherry-pick in the middle of it are named as git names them.
#[test]
fn the_words_of_a_refused_amend_as_git() {
    if !stock_git() {
        return;
    }
    for mark in [
        "cp .git/REBASE_HEAD .git/CHERRY_PICK_HEAD",
        "git rev-parse side > .git/CHERRY_PICK_HEAD",
        "cp .git/REBASE_HEAD .git/CHERRY_PICK_HEAD; rm .git/REBASE_HEAD",
        "git rev-parse side > .git/MERGE_HEAD",
        "true",
    ] {
        let [git, arks] = ["git", ARKS].map(|program| {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let script = format!(
                "{SETUP}\nset +e; GIT_SEQUENCE_EDITOR='sed -i.bak s/^pick/edit/' git rebase -q -i main~1
                 {mark}"
            );
            let (code, _, err) = sh(dir, "git", &script);
            assert_eq!(code, Some(0), "{mark}: {err}");
            let (code, _, err) = sh(dir, program, "$P commit -q --amend -m new");
            (code, err, sh(dir, "git", "git log -1 --format=%s").1)
        });
        assert_eq!(git, arks, "{mark}: git (left) and arks (right)");
    }
}

/// Fixed values, for a run without git.
#[test]
fn the_picked_commit_keeps_its_author() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let script = format!(
        "{}\nset +e; $P cherry-pick side; echo r > f; $P add f
$P commit -q --amend --no-edit; echo $?; $P commit -qm own; $P log -1 --format='%an %at %s'",
        SETUP.replace("git ", "$P ")
    );
    let (_, out, err) = sh(dir, ARKS, &script);
    assert!(out.ends_with("128\nA 1600000000 own\n"), "{out}{err}");
}
