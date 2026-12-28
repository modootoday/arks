//! `pull` of several branches asks how to reconcile them, as for one branch.
//!
//! Cite: <https://git-scm.com/docs/git-pull>, <https://git-scm.com/docs/git-config>
//! (`pull.rebase`, `pull.ff`). Every row was measured with git 2.43.0 and 2.56.1.

use std::path::Path;
use std::process::{Command, Output};

fn arks(dir: &Path, args: &[&str]) -> Output {
    let settings = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut arks = Command::new(env!("CARGO_BIN_EXE_arks"));
    arks.args(args).current_dir(dir);
    arks.env("GIT_CONFIG_GLOBAL", settings);
    arks.env("GIT_CONFIG_NOSYSTEM", "1");
    for who in ["AUTHOR", "COMMITTER"] {
        arks.env(format!("GIT_{who}_NAME"), "A");
        arks.env(format!("GIT_{who}_EMAIL"), "a@example.com");
    }
    arks.env("ARKS_PERSONALITY", "git").output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {said}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

const ASKS: &str = "fatal: Need to specify how to reconcile divergent branches.";
const ONLY: &str = "fatal: Cannot fast-forward to multiple branches.";

/// The branch checked out, the setting, the arguments, and the last line of the refusal, or the
/// number of parents of the new commit.
const ROWS: &[(&str, &str, &str, Result<usize, &str>)] = &[
    ("main", "", ". a b", Err(ASKS)),
    ("own", "", ". a b", Err(ASKS)),
    ("own", "", "--squash . a b", Err(ASKS)),
    ("own", "", "--no-commit . a b", Err(ASKS)),
    ("own", "advice.diverging=false", ". a b", Err(ASKS)),
    // One of them contains the others, or HEAD: that makes no difference.
    ("main", "", ". a a-more", Err(ASKS)),
    ("main", "", ". main a", Err(ASKS)),
    ("main", "", ". a a", Err(ASKS)),
    ("main", "pull.ff=only", ". a b", Err(ONLY)),
    ("main", "pull.ff=only", ". a a-more", Err(ONLY)),
    ("main", "", "--ff-only . main main", Err(ONLY)),
    ("own", "", "--ff-only . a b", Err(ONLY)),
    ("own", "pull.rebase=false", ". a b", Ok(3)),
    ("own", "pull.ff=true", ". a b", Ok(3)),
    ("own", "", "--no-rebase . a b", Ok(3)),
    ("own", "", "--ff . a b", Ok(3)),
    // Nothing new: there is nothing to ask.
    ("own", "", ". main main", Ok(1)),
];

#[test]
fn several_branches_need_a_choice() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let commit = |name: &str| {
        std::fs::write(dir.join(name), name).unwrap();
        ok(dir, &["add", name]);
        ok(dir, &["commit", "-q", "-m", name]);
    };
    ok(dir, &["init", "-q", "-b", "main"]);
    commit("one");
    for name in ["a", "b", "own"] {
        ok(dir, &["checkout", "-q", "-b", name, "main"]);
        commit(name);
    }
    ok(dir, &["checkout", "-q", "-b", "a-more", "a"]);
    commit("more");
    for (branch, setting, args, expected) in ROWS {
        ok(dir, &["checkout", "-q", "-B", "work", branch]);
        let before = ok(dir, &["rev-parse", "HEAD"]);
        let setting: Vec<&str> = setting.split_terminator(' ').collect();
        let setting = setting.iter().flat_map(|s| ["-c", *s]);
        let words: Vec<&str> = setting.chain(["pull"]).chain(args.split(' ')).collect();
        let out = arks(dir, &words);
        let said = String::from_utf8(out.stderr).unwrap();
        match expected {
            Ok(parents) => {
                assert_eq!(out.status.code(), Some(0), "{words:?}: {said}");
                let line = ok(dir, &["rev-list", "--parents", "-1", "HEAD"]);
                assert_eq!(line.split(' ').count() - 1, *parents, "{words:?}");
            }
            Err(last) => {
                assert_eq!(out.status.code(), Some(128), "{words:?}: {said}");
                assert_eq!(said.lines().last(), Some(*last), "{words:?}");
                assert_eq!(ok(dir, &["rev-parse", "HEAD"]), before, "{words:?}");
                assert_eq!(ok(dir, &["status", "--porcelain"]), "", "{words:?}");
            }
        }
    }
}

/// Two values of `branch.<name>.merge`: `pull` without arguments takes both.
#[test]
fn two_configured_branches_are_pulled() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let commit = |name: &str| {
        std::fs::write(dir.join(name), name).unwrap();
        ok(dir, &["add", name]);
        ok(dir, &["commit", "-q", "-m", name]);
        ok(dir, &["rev-parse", "HEAD"])
    };
    ok(dir, &["init", "-q", "-b", "main"]);
    commit("one");
    let tips = ["a", "b", "own"].map(|name| {
        ok(dir, &["checkout", "-q", "-b", name, "main"]);
        commit(name)
    });
    ok(dir, &["config", "branch.own.remote", "."]);
    ok(dir, &["config", "branch.own.merge", "refs/heads/a"]);
    ok(
        dir,
        &["config", "--add", "branch.own.merge", "refs/heads/b"],
    );

    for (option, last) in [("-q", ASKS), ("--ff-only", ONLY)] {
        let out = arks(dir, &["pull", option]);
        let said = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(128), "{option}: {said}");
        assert_eq!(said.lines().last(), Some(last), "{option}");
        assert_eq!(ok(dir, &["rev-parse", "HEAD"]), tips[2], "{option}");
    }
    ok(dir, &["pull", "-q", "--no-rebase", "--no-edit"]);
    let made = ok(dir, &["log", "-1", "--format=%P%n%s"]);
    let [a, b, own] = &tips;
    let expected = format!("{own} {a} {b}\nMerge branches 'a' and 'b' into own");
    assert_eq!(made, expected);
}
