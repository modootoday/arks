//! `pull` and `merge` while a cherry-pick is resolved but not concluded: refused, and
//! nothing moves, also when a fast-forward is possible or there is nothing to merge.
//!
//! Primary: <https://git-scm.com/docs/git-merge>, <https://git-scm.com/docs/git-pull>.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `ahead` is in front of `main`, `beside` has left it, and `behind` is in it.
const SETUP: &str = "set -e; git init -q -b main .; echo 1 > a; git add a; git commit -qm base
git branch behind; git checkout -q -b x; echo x > a; git commit -qam x
git checkout -q -b beside main; echo b > b; git add b; git commit -qm beside
git checkout -q main; echo 2 > a; git commit -qam main
git checkout -q -b ahead; echo n > n; git add n; git commit -qm ahead; git checkout -q main
git cherry-pick x > /dev/null 2>&1 || true; echo resolved > a; git add a";

const COMMANDS: &[&str] = &[
    "pull -q --ff-only .",
    "-c pull.ff=only pull -q .",
    "pull -q --squash --ff-only .",
    "pull -q --no-rebase .",
    "pull -q --no-rebase --autostash .",
    "merge -q --ff-only",
    "merge -q",
];

const STATE: &str = "git log --format=%s; git status --porcelain; cat a; ls .git | grep _HEAD";

fn sh(dir: &Path, script: &str) -> (Option<i32>, String) {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

fn run(program: &str, command: &str, branch: &str) -> (Option<i32>, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    assert_eq!(sh(dir, SETUP).0, Some(0));
    let before = sh(dir, STATE).1;
    let code = sh(dir, &format!("'{program}' {command} {branch} 2>&1")).0;
    (code, before, sh(dir, STATE).1)
}

#[test]
fn nothing_moves_beside_a_resolved_pick() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for command in COMMANDS {
        for branch in ["ahead", "beside", "behind"] {
            for program in ["git", ARKS] {
                let (code, before, after) = run(program, command, branch);
                assert_eq!(code, Some(128), "{program} {command} {branch}");
                // `pull` writes `FETCH_HEAD`.
                let after = after.replace("FETCH_HEAD\n", "").replace("ORIG_HEAD\n", "");
                assert_eq!(before, after, "{program} {command} {branch}");
            }
        }
    }
}
