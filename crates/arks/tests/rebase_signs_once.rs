//! `rebase` where `--signoff`, a hook and a wrong todo list meet: what is said and
//! committed must be the same as with git. Stock git is only a test oracle.
#![cfg(unix)]

use std::process::Command;

/// `topic` has two commits, and `main` one of its own.
const SETUP: &str = r#"git init -q -b main .
commit() { echo "$1" > "$1"; git add "$1"; git commit -qm "$1" -m "$2"; }
commit base; git checkout -q -b topic; commit one 'first  body'; commit two 'second body'
git checkout -q main; commit other; git checkout -q topic
hook() { mkdir -p .git/hooks; printf '#!/bin/sh\n%s\n' "$2" > ".git/hooks/$1"; chmod +x ".git/hooks/$1"; }
"#;

const CASES: &[&str] = &[
    // The apply backend signs once, and `applypatch-msg` has the last word.
    "$P rebase --apply --signoff main",
    "hook applypatch-msg 'echo added >> \"$1\"'; $P rebase --apply --signoff main",
    "hook applypatch-msg 'grep -v Signed \"$1\" > m; cat m > \"$1\"; rm m'; $P rebase --apply --signoff main",
    "hook applypatch-msg 'echo new > \"$1\"'; $P rebase --apply --signoff main",
    "hook applypatch-msg 'exit 1'; $P rebase --apply --signoff main",
    // The merge backend cleans a signed message, also of what the hook leaves.
    "$P rebase --signoff main",
    "hook prepare-commit-msg 'grep -v Signed \"$1\" > m; cat m > \"$1\"; rm m'; $P rebase --signoff main",
    "hook prepare-commit-msg 'echo >> \"$1\"; echo >> \"$1\"; echo \"#z  \" >> \"$1\"'; $P rebase --signoff main",
    "hook prepare-commit-msg 'echo >> \"$1\"; echo >> \"$1\"; echo \"#z  \" >> \"$1\"'; $P rebase main",
    "hook prepare-commit-msg 'grep -v Signed \"$1\" > m; cat m > \"$1\"; rm m; test \"$(git log -1 --format=%s)\" != one'
     GIT_SEQUENCE_EDITOR='sed -i.bak 2s/pick/squash/' $P rebase -q -i --signoff main",
    // A wrong list is named before a hook runs.
    "GIT_SEQUENCE_EDITOR='sed -i.bak 1s/pick/edit/' $P rebase -q -i main >/dev/null 2>&1
     sed -i.bak 1s/pick/pikc/ .git/rebase-merge/git-rebase-todo; echo x >> one; git add one
     hook pre-commit 'echo HOOK; exit 1'; $P rebase --continue 2>/dev/null; echo $?; git diff --cached --stat",
];

fn run(program: &str, case: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new("sh")
        .args(["-c", &format!("{SETUP}{case}\necho \"= $?\"; git log --format=%B%x00 main..; ls .git | grep rebase")])
        .current_dir(tmp.path())
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", tmp.path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("LC_ALL", "C")
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn signoff_hooks_and_a_wrong_list_as_git() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for case in CASES {
        let (git, arks) = (run("git", case), run(env!("CARGO_BIN_EXE_arks"), case));
        assert!(
            git.contains("\n= ") || git.starts_with("= "),
            "{case}: {git}"
        );
        if git != arks {
            wrong += &format!("== {case}\n-- git\n{git}\n-- arks\n{arks}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
