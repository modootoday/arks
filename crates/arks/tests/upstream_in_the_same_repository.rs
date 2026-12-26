//! `fetch` and `pull` on a branch whose upstream is a branch of the same repository, which git
//! writes as `branch.<name>.remote = .`.
//!
//! Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-branchnameremote>,
//! <https://git-scm.com/docs/git-pull>. Every row was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

fn arks(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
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
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let (code, out, err) = arks(dir, args);
    assert_eq!(code, Some(0), "{args:?}: {err}");
    out
}

fn commit(dir: &Path, name: &str) {
    fs::write(dir.join(name), name).unwrap();
    ok(dir, &["add", name]);
    ok(dir, &["commit", "-q", "-m", name]);
}

/// `up` is one commit ahead of `work`, which has it as upstream and is checked out; `other`
/// has a commit of its own.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    ok(path, &["init", "-q", "-b", "main"]);
    commit(path, "one");
    ok(path, &["checkout", "-q", "-b", "other"]);
    commit(path, "own");
    ok(path, &["checkout", "-q", "-b", "up", "main"]);
    commit(path, "two");
    ok(path, &["checkout", "-q", "-b", "work", "main"]);
    ok(path, &["branch", "-q", "--set-upstream-to=up"]);
    dir
}

fn subjects(dir: &Path) -> String {
    ok(dir, &["log", "--topo-order", "--format=%s"]).replace('\n', " ")
}

fn fetched(dir: &Path) -> Vec<String> {
    let text = fs::read_to_string(dir.join(".git/FETCH_HEAD")).unwrap();
    let after_id = |line: &str| line.split_once('\t').unwrap().1.to_string();
    text.lines().map(after_id).collect()
}

#[test]
fn pull_takes_the_upstream() {
    for args in [
        &["pull"][..],
        &["pull", "--rebase"],
        &["pull", "--ff-only"],
        &["pull", "--no-rebase"],
        &["pull", "."],
    ] {
        let dir = repository();
        ok(dir.path(), args);
        assert_eq!(subjects(dir.path()), "two one ", "{args:?}");
        assert_eq!(fetched(dir.path()), ["\tbranch 'up' of ."], "{args:?}");
    }
}

#[test]
fn pull_on_a_branch_with_commits_of_its_own() {
    for (option, code, expected) in [
        ("--rebase", 0, "own two one "),
        ("--ff-only", 128, "own one "),
        (
            "--no-rebase",
            0,
            "Merge branch 'up' into other two own one ",
        ),
    ] {
        let dir = repository();
        ok(dir.path(), &["checkout", "-q", "other"]);
        ok(dir.path(), &["branch", "-q", "--set-upstream-to=up"]);
        let (is, _, err) = arks(dir.path(), &["pull", "--no-edit", option]);
        assert_eq!(is, Some(code), "{option}: {err}");
        let mut left: Vec<String> = subjects(dir.path()).split(' ').map(String::from).collect();
        let mut right: Vec<String> = expected.split(' ').map(String::from).collect();
        left.sort();
        right.sort();
        assert_eq!(left, right, "{option}");
    }
}

#[test]
fn fetch_records_every_upstream_that_is_there() {
    let dir = repository();
    let dir = dir.path();
    ok(dir, &["fetch"]);
    assert_eq!(fetched(dir), ["\tbranch 'up' of ."]);
    ok(
        dir,
        &["config", "--add", "branch.work.merge", "refs/heads/gone"],
    );
    ok(
        dir,
        &["config", "--add", "branch.work.merge", "refs/heads/other"],
    );
    ok(dir, &["fetch", "."]);
    assert_eq!(
        fetched(dir),
        ["\tbranch 'up' of .", "\tbranch 'other' of ."]
    );
    ok(dir, &["fetch", ".", "main"]);
    assert_eq!(fetched(dir), ["\tbranch 'main' of ."]);
    ok(dir, &["checkout", "-q", "main"]);
    ok(dir, &["fetch", "."]);
    assert_eq!(fetched(dir), ["\t."]);
}

#[test]
fn an_upstream_that_is_gone() {
    let dir = repository();
    let dir = dir.path();
    ok(dir, &["branch", "-q", "-D", "up"]);
    ok(dir, &["fetch"]);
    assert!(fetched(dir).is_empty());
    for args in [&["pull"][..], &["pull", "--rebase"]] {
        let (code, _, err) = arks(dir, args);
        assert_eq!(code, Some(1), "{args:?}: {err}");
        assert!(
            err.contains("specifies to merge with the ref 'refs/heads/up'\n"),
            "{err}"
        );
        assert_eq!(subjects(dir), "one ");
    }
}
