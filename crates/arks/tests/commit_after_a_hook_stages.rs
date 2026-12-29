//! `commit` when its `pre-commit` hook stages something, or takes something away.
//!
//! The commit has what is staged when the hook ends. With paths the hook stages into an
//! index of the commit, and the index of the repository keeps what it had. Git
//! behaviour: <https://git-scm.com/docs/githooks#_pre_commit>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `f` and `g` are staged, `k` has an edit that is not.
/// The commits have one fixed time, because `git log` lists them by it.
const SETUP: &str = "set -e; export GIT_COMMITTER_DATE='1700000000 +0000'
G() { $P -c core.hooksPath=/dev/null \"$@\"; }
G init -q -b main .; echo 0 > f; echo k > k; echo g > g; G add f k g; G commit -qm 0
echo 1 > f; G commit -qam 1; echo bad > f; G add f; echo gg > g; G add g; echo work > k";

/// The same, in a merge that was resolved.
const MERGE: &str = "set -e; export GIT_COMMITTER_DATE='1700000000 +0000'
G() { $P -c core.hooksPath=/dev/null \"$@\"; }
G init -q -b main .; echo 0 > f; echo k > k; echo g > g; G add f k g; G commit -qm 0
G checkout -q -b s; echo s > s; echo s > f; G add .; G commit -qm s
G checkout -q main; echo t > t; echo m > f; G add .; G commit -qm t
G merge -q s > /dev/null || true; echo both > f; G add f; echo work > k";

const HOOKS: &[&str] = &[
    ":",
    "echo fixed > f; $P add f",
    "echo fixed > g; $P add g",
    "echo n > n; $P add n",
    "$P rm -q --cached k",
    // As `lint-staged` does: what is staged is in no file.
    "b=$(echo staged | git hash-object -w --stdin); git update-index --cacheinfo 100644,$b,f",
    "git read-tree HEAD",
    "echo fixed > f; $P add f; exit 1",
    "$P add -u",
];

const COMMITS: &[&str] = &[
    "commit -qm one",
    "commit -qam one",
    "commit -qm one -- f",
    "commit -qm one -o f k",
    "commit -qm one -i k",
    "commit -q --amend --no-edit",
    "commit -q --amend --no-edit f",
    "commit -q --amend --no-edit -a",
    "commit -qm one --allow-empty",
    "commit -qm one --no-verify",
    "commit -qam one --no-verify",
];

const STATE: &str = "git log --format=%s -3; git ls-tree -r HEAD; git ls-files -s
git status --porcelain; ls .git | grep -E 'lock|index|MERGE_'";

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
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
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

/// `setup` made by `maker`, with `hook` as its `pre-commit`.
fn repository(maker: &str, setup: &str, hook: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(dir, maker, setup);
    assert_eq!(code, Some(0), "{err}");
    std::fs::create_dir_all(dir.join(".git/hooks")).unwrap();
    let file = dir.join(".git/hooks/pre-commit");
    std::fs::write(file, format!("#!/bin/sh\n{hook}\n")).unwrap();
    sh(dir, maker, "chmod +x .git/hooks/pre-commit");
    tmp
}

/// Run `commits` with every hook of `hooks` and tell where arks differs from git, in
/// the exit status or in what is there afterwards.
fn compare(setup: &str, hooks: &[&str], commits: &[&str]) {
    if !stock_git() {
        return;
    }
    let mut wrong = String::new();
    for hook in hooks {
        for commit in commits {
            let said = |program: &str| {
                let tmp = repository("git", setup, hook);
                let (code, ..) = sh(tmp.path(), program, &format!("$P {commit}"));
                (code, sh(tmp.path(), "git", STATE).1)
            };
            let (git, arks) = (said("git"), said(ARKS));
            if git != arks {
                wrong += &format!("== {hook}; {commit}\ngit {git:?}\narks {arks:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn a_hook_that_stages_as_git() {
    compare(SETUP, HOOKS, COMMITS);
}

#[test]
fn a_hook_that_stages_in_a_merge_as_git() {
    compare(MERGE, HOOKS, &["merge --continue", "commit -q --no-edit"]);
}

/// Nothing is staged when `commit` begins: there is no commit, whatever the hook stages.
#[test]
fn nothing_to_commit_before_the_hook_as_git() {
    let setup = format!("{SETUP}\nG reset -q --hard");
    let hooks = ["echo n > n; $P add n", "echo fixed > f; $P add f", ":"];
    let commits = [
        "commit -qm one",
        "commit -qam one",
        "commit -qm one -- f",
        "commit -qm one --allow-empty",
    ];
    compare(&setup, &hooks, &commits);
}

/// The commit goes on top of the one that was there before the hook, or not at all.
#[test]
fn a_hook_that_moves_head_as_git() {
    let setup =
        format!("{SETUP}\nG branch o HEAD~1; G commit -q --allow-empty -m last; G branch same");
    let hooks = [
        "git commit -q --no-verify -m inner",
        "git symbolic-ref HEAD refs/heads/o",
        "git symbolic-ref HEAD refs/heads/same",
        "git checkout -q -b new",
        "git reset -q --soft HEAD~1",
    ];
    let commits = [
        "commit -qm one",
        "commit -qam one",
        "commit -qm one -- f",
        "commit -qm one --allow-empty",
        "commit -q --amend --no-edit",
    ];
    compare(&setup, &hooks, &commits);
    let stages = ["git commit -q --no-verify -m inner; echo more > f; git add f"];
    compare(&setup, &stages, &commits[..1]);
}

#[test]
fn without_a_commit_as_git() {
    let setup = "$P init -q -b main .; echo f > f; $P add f";
    let hooks = ["git commit -q --no-verify -m inner", "echo ran > ran"];
    let commits = [
        "commit -qm one",
        "commit -qm one --amend",
        "commit -qam one",
    ];
    compare(setup, &hooks, &commits);
}

/// Git takes the lock of the index before the hook runs.
#[test]
fn a_locked_index_as_git() {
    let locked = |setup: &str| format!("{setup}\n: > .git/index.lock");
    compare(&locked(SETUP), &["echo ran > ran"], COMMITS);
    let ends = ["merge --continue", "commit -q --no-edit"];
    compare(&locked(MERGE), &["echo ran > ran"], &ends);
}

/// Fixed values, for a run without git.
#[test]
fn the_commit_has_what_the_hook_stages() {
    let hook = "echo fixed > f; $P add f; echo n > n; $P add n";
    for (commit, status) in [
        ("commit -qm one", " M k\n"),
        ("commit -qm one -- f", "MM f\nM  g\n M k\nD  n\n?? n\n"),
        ("commit -q --amend --no-edit", " M k\n"),
    ] {
        let tmp = repository(ARKS, SETUP, hook);
        let script = format!("$P {commit} && $P show HEAD:f HEAD:n; $P status --porcelain");
        let (_, out, err) = sh(tmp.path(), ARKS, &script);
        assert_eq!(out, format!("fixed\nn\n{status}"), "{commit}: {err}");
    }
}
