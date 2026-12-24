//! A branch that moves while its rebase is stopped is not overwritten at the
//! end, and `--abort` puts it back.
//!
//! Git behaviour: git-rebase(1) <https://git-scm.com/docs/git-rebase>.
//! `matches_stock_git` runs every case with stock git as well.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// `topic` has c1 to c3 and `part` is on c2; c2 conflicts with `main`. No commit changes `k`.
/// `post-rewrite` notes how many commits it is told and what `k` holds then.
const SETUP: &str = "set -e; git init -q -b main .; echo 1 > a; echo k > k; git add a k; git commit -qm base
git checkout -q -b topic; for n in 1 2 3; do echo $n > f$n; [ $n != 2 ] || echo 2 > a; git add .; git commit -qm c$n; done
git branch part topic~1; git checkout -q main; echo 3 > a; git commit -qam m; git checkout -q topic
printf '#!/bin/sh\\necho $1 $(wc -l) $(cat k) >> .git/told\\n' > .git/hooks/post-rewrite; chmod +x .git/hooks/post-rewrite";

const STATE: &str = "git status --porcelain -b; git log --format=%s -4; git for-each-ref --format='%(refname) %(subject)'
git reflog -2 topic --format=%gs; git reflog -2 part --format=%gs; ls .git | grep rebase; cat k; git stash list; cat .git/told";

/// An edit that `--autostash` sets aside, and a rebase that stops.
const START: &str = "echo edit > k; $P rebase --autostash main";
const START_REFS: &str = "echo edit > k; $P rebase --autostash --update-refs main";
const MOVE_PART: &str = "git update-ref refs/heads/part main";
const PART_BACK: &str = "git update-ref refs/heads/part ORIG_HEAD~1";
const DROP_EDIT: &str = "git checkout -q k";
const CONTINUE: &str = "$P rebase --continue";

const ON: &str = "echo r > a; git add a; $P rebase --continue";
const MOVE: &str = "git update-ref refs/heads/topic main";

const CASES: &[&[&str]] = &[
    &["$P rebase main", MOVE, ON],
    &["$P rebase main", MOVE, ON, "$P rebase --abort"],
    &[
        "$P rebase main",
        MOVE,
        ON,
        "git update-ref refs/heads/topic ORIG_HEAD",
        "$P rebase --continue",
    ],
    &["$P rebase main", MOVE, "$P rebase --abort"],
    &["$P rebase main", MOVE, "$P rebase --skip"],
    &["$P rebase main", "git update-ref -d refs/heads/topic", ON],
    &["$P rebase --apply main", MOVE, "$P rebase --abort"],
    &["$P rebase --exec 'git update-ref refs/heads/topic main' -X ours main"],
    &["$P rebase --update-refs main", ON],
    &[
        "$P rebase --update-refs main",
        "git update-ref refs/heads/part main",
        ON,
    ],
    &[
        "$P rebase --update-refs main",
        "git update-ref -d refs/heads/part",
        ON,
    ],
    &["$P rebase main", "$P rebase --abort"],
    // The edit is back after `--abort`, and in the stash after `--quit`.
    &[START, MOVE, ON, "$P rebase --abort"],
    &[START, MOVE, ON, "$P rebase --quit"],
    &[START, MOVE, "$P rebase --abort"],
    // It is back before the branches of `--update-refs` move, and `--abort` resets it.
    &[START_REFS, MOVE_PART, ON],
    &[START_REFS, MOVE_PART, ON, "$P rebase --continue"],
    &[START_REFS, MOVE_PART, ON, "$P rebase --abort"],
    &[START_REFS, MOVE_PART, ON, "$P rebase --quit"],
    &[START_REFS, MOVE_PART, "$P rebase --abort"],
    &[START_REFS, ON],
    // After that stop only `--abort` and `--quit` end the rebase, and `post-rewrite` has run.
    &[START_REFS, MOVE_PART, ON, DROP_EDIT, CONTINUE],
    &[START_REFS, MOVE_PART, ON, PART_BACK, CONTINUE],
    &[START_REFS, MOVE_PART, ON, PART_BACK, DROP_EDIT, CONTINUE],
    &[START_REFS, MOVE_PART, ON, "git add k", CONTINUE],
    &[
        START_REFS,
        MOVE_PART,
        ON,
        "git commit -qam mine",
        PART_BACK,
        CONTINUE,
    ],
    &[START_REFS, MOVE_PART, ON, "$P rebase --skip"],
    &[START_REFS, MOVE_PART, ON, PART_BACK, "$P rebase --abort"],
    &[
        "$P rebase --update-refs main",
        MOVE_PART,
        ON,
        PART_BACK,
        CONTINUE,
    ],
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
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

/// Exit status and what is said about refs, for every command; then the state.
fn run(program: &str, commands: &[&str]) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, text) = sh(dir, "git", SETUP);
    assert_eq!(code, Some(0), "{text}");
    let mut all = String::new();
    for command in commands {
        let (code, text) = sh(dir, program, command);
        let said: Vec<&str> = text
            .split(['\n', '\r'])
            .map(|l| l.trim_start_matches("\x1b[K"))
            .filter(|l| {
                ["error", "Success", "Updated", "Failed", "\t"]
                    .iter()
                    .any(|start| l.starts_with(start))
            })
            .collect();
        all += &format!("$ {command}\n{}\n=> {code:?}\n", said.join("\n"));
    }
    all + &sh(dir, program, STATE).1
}

fn stock_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

#[test]
fn a_moved_branch_is_not_overwritten() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let state = run(ARKS, CASES[0]);
    assert!(state.contains("=> Some(1)\n## HEAD (no branch)"), "{state}");
    assert!(state.contains("refs/heads/topic m\n"), "{state}");
}

#[test]
fn the_edits_are_back_when_another_branch_has_moved() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let own = "echo own > a; git stash push -q; git stash list";
    let state = run(ARKS, &[own, START_REFS, MOVE_PART, ON, DROP_EDIT, CONTINUE]);
    assert!(state.contains("=> Some(1)\n## topic\n"), "{state}");
    assert!(
        state.contains("\nrebase-merge\nk\nstash@{0}: WIP on topic"),
        "{state}"
    );
    let state = run(ARKS, &[START_REFS, MOVE_PART, ON]);
    assert!(state.contains("=> Some(1)\n## topic\n M k\n"), "{state}");
    assert!(
        state.ends_with("\nrebase-merge\nedit\nrebase 3 k\n"),
        "{state}"
    );
}

#[test]
fn quit_says_where_the_edits_are() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    sh(dir, "git", SETUP);
    sh(dir, ARKS, START);
    let words = "Autostash exists; creating a new stash entry.\nYour changes are safe in the stash.\nYou can run \"git stash pop\" or \"git stash drop\" at any time.\n";
    assert_eq!(sh(dir, ARKS, "$P rebase --quit"), (Some(0), words.into()));
}

#[test]
fn matches_stock_git() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for commands in CASES {
        let (git, arks) = (run("git", commands), run(ARKS, commands));
        if git != arks {
            wrong += &format!("==== git\n{git}==== arks\n{arks}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
