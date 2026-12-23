//! `--abort` and `--skip` do not write over a file that git does not track.
//!
//! The stopped step deleted `u`, the user wrote a new one. Git refuses with
//! 128 and keeps the file and the state; an ignored file is replaced.
//! Git behaviour: git-reset(1) <https://git-scm.com/docs/git-reset>,
//! git-rebase(1) <https://git-scm.com/docs/git-rebase>. `matches_stock_git`
//! runs every case with stock git as well.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// `side` deletes `u` and changes `a`, in one commit and in two; so does `main`
/// with `a`.
const SETUP: &str =
    "set -e; git init -q -b main .; echo 1 > a; echo old > u; git add a u; git commit -qm base
git checkout -q -b two; git rm -q u; git commit -qm rm; echo 2 > a; git commit -qam two
git format-patch -q -2 --stdout > .git/mbox
git checkout -q -b side main; git rm -q u; echo 2 > a; git commit -qam side
git checkout -q main; echo 3 > a; git commit -qam main";

/// The operation that stops, and how it is ended. The last two only move HEAD,
/// to a commit that has the file.
const CASES: &[(&str, &str)] = &[
    ("$P rebase side", "$P rebase --abort"),
    ("$P rebase -i side", "$P rebase --abort"),
    ("$P rebase --apply side", "$P rebase --abort"),
    ("git checkout -q side; $P rebase main", "$P rebase --skip"),
    (
        "git checkout -q side; $P rebase --apply main",
        "$P rebase --skip",
    ),
    ("$P merge side", "$P merge --abort"),
    ("$P cherry-pick side", "$P cherry-pick --abort"),
    ("$P cherry-pick side", "$P cherry-pick --skip"),
    ("$P am .git/mbox", "$P am --abort"),
    ("git checkout -q side; false", "$P reset --merge main"),
    ("git checkout -q side; false", "$P reset --keep main"),
];

const STATE: &str = "cat u; git log --format=%s; git status --porcelain
ls -d .git/rebase-merge .git/rebase-apply .git/MERGE_HEAD .git/CHERRY_PICK_HEAD 2> /dev/null";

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
        .env("TERM", "xterm")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    let text = String::from_utf8_lossy(&out.stdout)
        .replace('\r', "\n")
        .replace("\x1b[K", "");
    let lines = text
        .lines()
        // git ends `rebase --apply` without the last line.
        .filter(|l| !l.starts_with("Successfully rebased"))
        .filter(|l| !l.trim().is_empty() && !l.starts_with("Rebasing ("));
    (out.status.code(), lines.map(|l| format!("{l}\n")).collect())
}

/// Exit status and output of the end, and what is there after it.
fn run(program: &str, (start, end): (&str, &str), ignored: bool) -> (Option<i32>, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, said) = sh(dir, program, SETUP);
    assert_eq!(code, Some(0), "{said}");
    let (code, said) = sh(dir, program, start);
    assert_ne!(code, Some(0), "{start}: {said}");
    let exclude = if ignored {
        "; echo u >> .git/info/exclude"
    } else {
        ""
    };
    sh(dir, program, &format!("echo mine > u{exclude}"));
    let (code, said) = sh(dir, program, end);
    (code, said, sh(dir, program, STATE).1)
}

fn stock_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

#[test]
fn an_untracked_file_is_kept() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for case in CASES {
        let (code, said, state) = run(ARKS, *case, false);
        assert!(
            state.starts_with("mine\n"),
            "{case:?}: {code:?} {said}{state}"
        );
        assert_eq!(code, Some(128), "{case:?}: {said}");
    }
}

#[test]
fn matches_stock_git() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for case in CASES {
        for ignored in [false, true] {
            let (git, arks) = (run("git", *case, ignored), run(ARKS, *case, ignored));
            if git != arks {
                wrong += &format!("{case:?} ignored {ignored}\n git {git:?}\narks {arks:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
