//! `rebase --root`: it starts with an empty work tree, so the files of later
//! commits are not in the way as untracked ones.
//!
//! Git behaviour: git-rebase(1)
//! <https://git-scm.com/docs/git-rebase#Documentation/git-rebase.txt---root>.
//! `matches_stock_git` runs every case with stock git as well.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// Three commits with a file each. `z` is changed by all if `$SHARED` is `yes`,
/// and if it is `below`, each has a file in `d/e` as well.
const SETUP: &str = "set -e; git init -q -b main .
for n in 1 2 3; do echo $n > f$n; [ \"$SHARED\" != yes ] || echo $n >> z
[ \"$SHARED\" != below ] || { mkdir -p d/e; echo $n > d/e/g$n; }; git add .; git commit -qm c$n; done";

const STATE: &str =
    "find . -name .git -prune -o -type f -print | sort; git status --porcelain; git log --format='%s|%b'; git show --format=%s --name-status | grep .
git reflog -8 --format=%gs | sed -E 's/checkout [0-9a-f]*$/checkout/; s/\\((edit|continue)\\)/(pick)/'; ls .git | grep rebase";

/// Rewrites or keeps the first commit, in every way.
const STARTS: &[&str] = &[
    "$P rebase --root",
    "$P rebase --root --signoff",
    "$P rebase --root -f",
    "$P rebase --root --apply",
    "GIT_SEQUENCE_EDITOR='sed -i.bak 1s/pick/reword/' $P rebase -i --root --signoff",
    "GIT_SEQUENCE_EDITOR='sed -i.bak 1s/pick/edit/' $P rebase -i --root",
    "GIT_SEQUENCE_EDITOR='sed -i.bak 2s/pick/edit/' $P rebase -i --root --signoff",
    "GIT_SEQUENCE_EDITOR='sed -i.bak 1d' $P rebase -i --root",
    "GIT_SEQUENCE_EDITOR='sed -i.bak 1s/pick/drop/' $P rebase -i --root",
    "GIT_SEQUENCE_EDITOR='sed -i.bak s/pick/drop/' $P rebase -i --root",
    "GIT_SEQUENCE_EDITOR='sed -i.bak 2s/pick/fixup/' $P rebase -i --root",
    "GIT_SEQUENCE_EDITOR='sed -i.bak \"1s/^/break\\\\\n/\"' $P rebase -i --root",
    "GIT_SEQUENCE_EDITOR='sed -i.bak \"1s/^/exec ls\\\\\n/\"' $P rebase -i --root",
];

const AFTER: &[&[&str]] = &[
    &["$P rebase --continue"],
    &["$P rebase --abort"],
    &["$P rebase --skip"],
    &["$P rebase --quit"],
    // A file of a later commit, made by the user at the stop.
    &[
        "test ! -d .git/rebase-merge || echo mine > f3",
        "$P rebase --continue",
        "cat f3; rm f3",
        "$P rebase --continue",
    ],
];

/// What the user has beside the tracked files before the start.
const BESIDE: &[&str] = &[
    "true",
    "echo mine > u",
    "echo mine >> f3",
    "echo mine >> f1; git add f1",
];

fn sh(dir: &Path, program: &str, shared: &str, script: &str) -> (Option<i32>, String) {
    let out = Command::new("sh")
        .args(["-c", &format!("exec 2>&1\n{script}")])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
        .env("SHARED", shared)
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

/// The exit status of every command, then the state.
fn run(program: &str, shared: &str, commands: &[&str]) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, text) = sh(dir, "git", shared, SETUP);
    assert_eq!(code, Some(0), "{text}");
    let mut all = String::new();
    for command in commands {
        let (code, text) = sh(dir, program, shared, command);
        // What a rebase says is compared elsewhere; here, whom it refuses.
        let said: String = text
            .lines()
            .filter(|l| l.starts_with(['\t', 'm']))
            .map(|l| format!("{l}\n"))
            .collect();
        all += &format!("$ {command}\n{said}=> {code:?}\n");
    }
    all + &sh(dir, program, shared, STATE).1
}

fn stock_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

#[test]
fn a_rewritten_first_commit_does_not_stop_the_next() {
    for start in ["--signoff", "-f"] {
        if !stock_git() {
            eprintln!("stock git not installed; skipped");
            return;
        }
        let state = run(ARKS, "", &[&format!("$P rebase --root {start}")]);
        assert!(
            state.contains("=> Some(0)\n./f1\n./f2\n./f3\nc3|"),
            "{state}"
        );
    }
}

/// There is no commit before the first line; its message must not go.
#[test]
fn a_run_cannot_start_the_list() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for word in ["fixup", "squash"] {
        let start = format!("GIT_SEQUENCE_EDITOR='sed -i.bak 1s/pick/{word}/' $P rebase -i --root");
        let state = run(ARKS, "", &[&start, "$P rebase --abort"]);
        assert!(!state.contains(&format!("{start}\n=> Some(0)")), "{state}");
        assert!(state.contains("c3|\nc2|\nc1|"), "{state}");
        assert!(!state.contains("rebase-merge"), "{state}");
    }
}

#[test]
fn matches_stock_git() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    let mut compare = |shared: &str, commands: &[&str]| {
        let (git, arks) = (run("git", shared, commands), run(ARKS, shared, commands));
        if git != arks {
            wrong += &format!("==== git\n{git}==== arks\n{arks}\n");
        }
    };
    for start in STARTS {
        for after in AFTER {
            compare("", &[&[*start], *after].concat());
        }
        for beside in BESIDE {
            compare("", &[beside, start, "$P rebase --abort", "cat u f3 f1"]);
        }
        // The later commits change a file that is not there without the first.
        compare("yes", &[start, "$P rebase --abort"]);
        compare(
            "yes",
            &["echo mine > u", start, "$P rebase --skip", "cat u"],
        );
        // Started in a directory that the empty start does not have.
        let below = format!("cd d/e; {start}");
        for after in [
            "$P rebase --continue",
            "$P rebase --abort",
            "$P rebase --skip",
        ] {
            compare("below", &[&below, after]);
        }
    }
    let at_break = STARTS[11];
    compare(
        "",
        &[
            at_break,
            "echo q > q; git add q; git commit -qm q",
            "$P rebase --continue",
        ],
    );
    compare(
        "",
        &[
            at_break,
            "echo mine > f1",
            "$P rebase --continue",
            "rm f1",
            "$P rebase --continue",
        ],
    );
    compare(
        "yes",
        &[STARTS[7], "echo x > z; git add z", "$P rebase --continue"],
    );
    compare(
        "",
        &[
            "echo mine >> f3",
            "$P rebase --root --signoff --autostash",
            "cat f3",
        ],
    );
    assert!(wrong.is_empty(), "{wrong}");
}
