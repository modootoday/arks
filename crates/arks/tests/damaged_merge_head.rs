//! `commit` and `merge --continue` when `MERGE_HEAD` is not what the merge wrote, compared
//! with git. A line that names no commit is refused: the side would be in no branch.
//!
//! Cite: gitrevisions(7), <https://git-scm.com/docs/gitrevisions>; git-merge(1),
//! <https://git-scm.com/docs/git-merge>. The rows are the same in 2.43.0 and 2.56.1.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// A merge of `side` whose conflict is resolved. `.git/side` is the file that the merge wrote.
const MERGE: &str = "set -e; git init -q -b main; echo 0 > f; git add f; git commit -qm base
git branch side; echo w > f; git commit -qam w; git checkout -q side; echo s > f; echo s > s
git add f s; git commit -qm s; git checkout -q main; git merge -q side > /dev/null && exit 9
echo both > f; git add f; cp .git/MERGE_HEAD .git/side
for hook in pre-commit commit-msg post-commit; do
    printf '#!/bin/sh\\necho %s >> .git/ran\\n' $hook > .git/hooks/$hook; chmod +x .git/hooks/$hook
done";

const AFTER: &str = "git log --format='%s|%P'; git reflog -1 --format=%gs; git status --porcelain
cat .git/ran; ls .git | grep -E '^MERGE_(HEAD|MODE|MSG)$'";

fn sh(program: &str, dir: &Path, script: &str) -> Output {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut command = Command::new("sh");
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    command
        .args(["-c", script])
        .current_dir(dir)
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_EDITOR", "echo editor >> .git/ran; true")
        .output()
        .unwrap()
}

/// How `script` ends in such a merge, what it gives as the reason, and what is there then.
fn ended(program: &str, script: &str) -> (Option<i32>, Option<String>, String) {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    let start = sh("git", dir, &format!("mkdir -p .git/hooks; {MERGE}"));
    assert!(start.status.success(), "{start:?}");
    let out = sh(program, dir, script);
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    let why = said.lines().find(|line| line.starts_with("fatal: "));
    let left = sh("git", dir, AFTER).stdout;
    let left = String::from_utf8_lossy(&left).into_owned();
    (out.status.code(), why.map(String::from), left)
}

#[test]
fn a_line_names_a_commit_or_the_commit_is_refused() {
    let missing = "echo 1234567890123456789012345678901234567890";
    for (lines, is_made) in [
        ("cat .git/side", true),
        ("cut -c1-20 .git/side", true),
        ("echo side", true),
        ("git tag -a -m t t side; echo t", true),
        // As git: no line, no other side.
        (":", true),
        ("cut -c1-3 .git/side", false),
        ("cat .git/side; echo 12345", false),
        ("echo; cat .git/side", false),
        ("cat .git/side; echo", false),
        ("echo \"$(cat .git/side) side\"", false),
        (missing, false),
        ("git rev-parse :f", false),
        ("printf '\\377\\n'", false),
    ] {
        for command in [
            "commit -m M",
            "commit",
            "commit -a -m M",
            "merge --continue",
        ] {
            let script = format!("{{ {lines}; }} > .git/MERGE_HEAD; $P {command}");
            let git = ended("git", &script);
            assert_eq!(ended(ARKS, &script), git, "{script}");
            assert_eq!(git.0 == Some(0), is_made, "{script}: {git:?}");
        }
        if !is_made {
            // The merge still waits: with the right file it is made.
            let again = "cp .git/side .git/MERGE_HEAD; $P commit -m M";
            let script = format!("{{ {lines}; }} > .git/MERGE_HEAD; $P commit -m M; {again}");
            let git = ended("git", &script);
            assert_eq!(ended(ARKS, &script), git, "{script}");
            assert_eq!(git.0, Some(0), "{script}: {git:?}");
        }
    }
}

/// Only with `no-ff` in `MERGE_MODE` does a side that another parent contains stay one.
#[test]
fn a_contained_side_is_no_parent() {
    for sides in [
        "side side",
        "side side~1",
        "side~1 side",
        "main side",
        "main",
        "main~1",
    ] {
        for mode in ["rm -f", "printf '' >", "printf no-ff >", "echo no-ff >"] {
            for command in ["commit -m M", "merge --continue"] {
                let script = format!(
                    "{mode} .git/MERGE_MODE; git rev-parse {sides} > .git/MERGE_HEAD; $P {command}"
                );
                let git = ended("git", &script);
                assert_eq!(ended(ARKS, &script), git, "{script}");
                assert_eq!(git.0, Some(0), "{script}: {git:?}");
            }
        }
    }
    let ahead = "echo n > n; git add n; git rev-parse side > .git/MERGE_HEAD";
    let script = format!("git reset -q --hard main~1; {ahead}; $P commit -m M");
    assert_eq!(ended(ARKS, &script), ended("git", &script));
}

/// Which of several reasons is the one that git gives.
#[test]
fn what_is_refused_first() {
    let bad = "echo 12345 > .git/MERGE_HEAD";
    let nothing = "git read-tree HEAD; git checkout -q f; rm s";
    for script in [
        &format!("{bad}; $P commit -m ''"),
        &format!("{bad}; $P commit --amend -m M"),
        &format!("{bad}; $P commit -m M f"),
        &format!("{bad}; $P commit --dry-run -m M"),
        &format!("{bad}; {nothing}; $P commit -m M"),
        &format!(": > .git/MERGE_HEAD; {nothing}; $P commit -m M"),
        &format!("{nothing}; $P commit -m M"),
        "rm .git/MERGE_HEAD; mkdir .git/MERGE_HEAD; $P commit -m M",
    ] {
        assert_eq!(ended(ARKS, script), ended("git", script), "{script}");
    }
}
