//! `branch` and `tag` do one thing at a time: options of two actions are refused, and nothing is
//! deleted, renamed or made. An option such as `--merged` asks for a list.
//!
//! Cite: <https://git-scm.com/docs/git-branch>, <https://git-scm.com/docs/git-tag>. Every code
//! and every state was measured with git 2.43.0 and 2.56.1.

use std::path::Path;
use std::process::Command;

/// The exit code and the output of `arks` as `git` in `dir`, away from the configuration of the
/// machine.
fn arks(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "a")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "a")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (out.status.code(), String::from_utf8(text).unwrap())
}

/// On `topic`, beside `main` and `t2`, with the tags `v1` and `v2` and one tracking branch.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "one"],
        &["branch", "t2"],
        &["tag", "v1"],
        &["tag", "v2"],
        &["update-ref", "refs/remotes/o/x", "HEAD"],
        &["checkout", "-q", "-b", "topic"],
    ] {
        let (code, text) = arks(dir.path(), args);
        assert_eq!(code, Some(0), "{args:?}: {text}");
    }
    dir
}

fn state(dir: &Path) -> String {
    let refs = arks(dir, &["for-each-ref", "--format=%(refname:short)"]).1;
    let config = std::fs::read_to_string(dir.join(".git/config")).unwrap();
    arks(dir, &["symbolic-ref", "HEAD"]).1 + &refs + &config
}

#[test]
fn two_actions_change_nothing() {
    let dir = repository();
    let dir = dir.path();
    let before = state(dir);
    for (code, line) in [
        (129, "branch --merged main -d t2"),
        (129, "branch -d t2 --merged"),
        (129, "branch --no-merged=main -D t2"),
        (129, "branch --contains=main -m foo"),
        (129, "branch --no-contains=main -M t2 t3"),
        (129, "branch --points-at=main -c n"),
        (129, "branch --list -C t2 n"),
        (129, "branch -d -m t2"),
        (129, "branch -c -m foo"),
        (129, "branch --merged main -u main"),
        (129, "branch --list --unset-upstream"),
        (129, "branch --show-current -d t2"),
        (129, "branch -u main --edit-description"),
        (128, "branch -a -d t2"),
        (128, "branch -r -a -d o/x"),
        (128, "branch -r n"),
        (128, "branch -a n main"),
        (128, "tag --merged main -d v1"),
        (128, "tag -d v1 --merged"),
        (128, "tag --points-at=main -v v1"),
        (128, "tag -n2 -d v1"),
        (129, "tag --list -d v1"),
        (129, "tag -d -v v1"),
        (129, "tag -f -d v1"),
        (129, "tag -m x -d v1"),
        (129, "tag -l -m x n"),
        (129, "tag --contains=main -a -m x n"),
        (129, "tag -n -f v1 main"),
        (129, "tag -f"),
    ] {
        let args: Vec<&str> = line.split(' ').collect();
        let (is, text) = arks(dir, &args);
        assert_eq!(is, Some(code), "{line}: {text}");
        assert!(!text.is_empty(), "{line}");
        assert_eq!(state(dir), before, "{line}");
    }
}

/// These stay allowed.
#[test]
fn one_action_with_options_that_fit() {
    for (line, gone, made) in [
        ("branch -v -d t2", "refs/heads/t2", ""),
        ("branch --sort=refname -d t2", "refs/heads/t2", ""),
        (
            "branch --contains main -d --no-delete",
            "",
            "refs/heads/main",
        ),
        ("branch -r -d o/x", "refs/remotes/o/x", ""),
        ("branch -a -m foo", "refs/heads/topic", "refs/heads/foo"),
        ("branch --sort=refname n", "", "refs/heads/n"),
        ("branch --format=x n main", "", "refs/heads/n"),
        ("branch --merged main n", "refs/heads/n", ""),
        ("tag --sort=refname -d v1", "refs/tags/v1", ""),
        ("tag --no-force -d v1", "refs/tags/v1", ""),
        ("tag --column n main", "", "refs/tags/n"),
    ] {
        let dir = repository();
        let args: Vec<&str> = line.split(' ').collect();
        let (code, text) = arks(dir.path(), &args);
        assert_eq!(code, Some(0), "{line}: {text}");
        let is_there = |name| arks(dir.path(), &["show-ref", "--verify", "-q", name]).0 == Some(0);
        assert!(gone.is_empty() || !is_there(gone), "{line}: {gone}");
        assert!(made.is_empty() || is_there(made), "{line}: {made}");
    }
}
