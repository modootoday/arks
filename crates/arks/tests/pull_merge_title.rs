//! The title of the merge that `pull` makes, also with several names.
//!
//! Git behaviour: <https://git-scm.com/docs/git-pull>, git-fmt-merge-msg(1).
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const SETUP: &str = "set -e; git init -q -b main u; cd u; echo 1 > f; git add f; git commit -qm base
for b in a b c; do git checkout -q -b $b main; echo $b > $b; git add $b; git commit -qm \"on $b\"; done
git tag t a; git checkout -q main; cd ..; git clone -q -b main u r; cd r
echo own > own; git add own; git commit -qm own; cd ../u; echo 2 > f; git commit -qam two";

const NAMES: &[&str] = &[
    "../u",
    "../u a",
    "../u a b",
    "../u b a",
    "../u a b c",
    "../u a a",
    "../u main a",
    "../u HEAD a",
    "../u t",
    "../u t b",
    "../u refs/heads/a refs/tags/t",
    "../u a:x b:y",
    ". origin/a",
    ". origin/a origin/b",
];

const OPTIONS: &[&str] = &[
    "",
    "--no-commit",
    "--log",
    "--log=0",
    "--signoff",
    "--log --signoff",
];

fn sh(dir: &Path, program: &str, script: &str) -> (Option<i32>, String) {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

#[test]
fn as_in_stock_git() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for branch in ["main", "topic"] {
        for names in NAMES {
            for option in OPTIONS {
                let run = |program: &str| {
                    let tmp = tempfile::tempdir().unwrap();
                    let (code, out) = sh(tmp.path(), "git", SETUP);
                    assert_eq!(code, Some(0), "{out}");
                    let dir = tmp.path().join("r");
                    sh(&dir, "git", &format!("git branch -m {branch}"));
                    let pull = format!("$P pull -q --no-rebase --no-edit {option} {names}");
                    let (code, _) = sh(&dir, program, &pull);
                    let state = "git log -1 --format=%B%p; cat .git/MERGE_MSG 2> /dev/null";
                    (code, sh(&dir, program, state).1)
                };
                let (git, arks) = (run("git"), run(env!("CARGO_BIN_EXE_arks")));
                if git != arks {
                    wrong += &format!(
                        "==== {option} {names} on {branch}\n git {git:?}\narks {arks:?}\n"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
