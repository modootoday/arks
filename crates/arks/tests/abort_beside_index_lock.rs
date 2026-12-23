//! The commands that give up a merge, cherry-pick, revert or `am` while another command
//! holds `.git/index.lock`: they end with 128, and nothing has changed.
//!
//! Git behaviour: <https://git-scm.com/docs/git-merge> (`--abort`),
//! <https://git-scm.com/docs/git-cherry-pick#_sequencer_subcommands>, git-am(1).
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const SETUP: &str = "set -e; git init -q -b main .; echo 1 > a; git add a; git commit -qm base
git checkout -q -b other; echo 2 > a; echo n > n; git add a n; git commit -qm other
echo p > p; git add p; git commit -qm more; git format-patch -q -2 --stdout > .git/mails
git checkout -q main; echo 3 > a; echo k > k; git add a k; git commit -qm main";

/// What stops, and the commands that give it up.
const ROWS: &[(&str, &[&str])] = &[
    ("merge other", &["merge --abort"]),
    (
        "cherry-pick other~1",
        &["cherry-pick --abort", "cherry-pick --skip"],
    ),
    (
        "cherry-pick main..other",
        &["cherry-pick --abort", "cherry-pick --skip"],
    ),
    (
        "revert --no-edit other~1",
        &["revert --abort", "revert --skip"],
    ),
    (
        "revert --no-edit other~1 other",
        &["revert --abort", "revert --skip"],
    ),
    ("am -q -3 .git/mails", &["am --abort", "am --skip"]),
];

/// The branch, the index, the work tree and all files of the operation.
const STATE: &str = "git rev-parse HEAD; git symbolic-ref -q HEAD; git ls-files -s
for f in $(find . -path ./.git -prune -o -type f -print | sort) \\
  $(find .git/sequencer .git/rebase-apply -type f 2> /dev/null | sort) \\
  $(ls -d .git/*_HEAD .git/*_MSG .git/*_MODE 2> /dev/null); do echo \"== $f\"; cat $f; done";

fn sh(dir: &Path, program: &str, script: &str) -> (Option<i32>, String) {
    let out = Command::new("sh")
        .args(["-c", &format!("exec 2>&1\n{script}")])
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

/// `start` stops the operation, `program` gives it up. Returns the state before that, the
/// exit status, the first line that it says, and the state after it.
fn run(start: &str, program: &str, stop: &str, end: &str) -> [String; 3] {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, out) = sh(dir, start, SETUP);
    assert_eq!(code, Some(0), "{out}");
    let (code, out) = sh(dir, start, &format!("$P {stop}"));
    assert_ne!(code, Some(0), "{stop}: {out}");
    let before = sh(dir, program, STATE).1;
    let locked = format!("touch .git/index.lock; $P {end}; r=$?; rm .git/index.lock; exit $r");
    let (code, out) = sh(dir, program, &locked);
    let first = out.lines().next().unwrap_or_default();
    let (says, path) = first.split_once('\'').unwrap_or((first, ""));
    let file = path.rsplit('/').next().unwrap_or_default();
    let said = format!("{code:?} {says}{file}");
    [before, said, sh(dir, program, STATE).1]
}

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

#[test]
fn nothing_changes_as_in_stock_git() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for (stop, ends) in ROWS {
        for end in *ends {
            let git = run("git", "git", stop, end);
            assert_eq!(git[0], git[2], "{stop}; {end}");
            assert_eq!(run("git", ARKS, stop, end), git, "{stop}; {end}");
        }
    }
}

/// The same after a stop of arks itself.
#[test]
fn nothing_changes_after_a_stop_of_arks() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for (stop, ends) in ROWS {
        for end in *ends {
            let [before, said, after] = run(ARKS, ARKS, stop, end);
            assert_eq!(after, before, "{stop}; {end}");
            assert_eq!(
                said, "Some(128) fatal: Unable to create index.lock': File exists.",
                "{stop}; {end}"
            );
        }
    }
}
