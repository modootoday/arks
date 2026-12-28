//! `rebase` leaves out the commits that upstream took back: the reflog of the upstream names
//! them.
//!
//! Cite: git-rebase(1), `--fork-point`, <https://git-scm.com/docs/git-rebase>. Every row was
//! measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const UP: &str = "refs/remotes/origin/main";

fn arks(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "a");
        command.env(format!("GIT_{who}_EMAIL"), "a@example.com");
    }
    command
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git");
    command.output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {said}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn commit(dir: &Path, name: &str) -> String {
    fs::write(dir.join(name), name).unwrap();
    ok(dir, &["add", name]);
    ok(dir, &["commit", "-q", "-m", name]);
    ok(dir, &["rev-parse", "HEAD"])
}

/// `topic` has `mine` on `two` on `one`. Its upstream was at `two` and is now `three` on `one`.
fn upstream_took_back(dir: &Path) {
    ok(dir, &["init", "-q", "-b", "main"]);
    let one = commit(dir, "one");
    let two = commit(dir, "two");
    ok(dir, &["checkout", "-q", "--detach", &one]);
    let three = commit(dir, "three");
    ok(dir, &["checkout", "-q", "-b", "topic", &two]);
    ok(dir, &["update-ref", "-m", "fetch", UP, &two]);
    commit(dir, "mine");
    ok(dir, &["update-ref", "-m", "fetch", UP, &three]);
    ok(dir, &["config", "remote.origin.url", "../none"]);
    let spec = "+refs/heads/*:refs/remotes/origin/*";
    ok(dir, &["config", "remote.origin.fetch", spec]);
    ok(dir, &["config", "branch.topic.remote", "origin"]);
    ok(dir, &["config", "branch.topic.merge", "refs/heads/main"]);
}

/// The exit code and the subjects of `topic`, the newest first. Then `topic` is as before.
fn row(dir: &Path, args: &str) -> String {
    let before = ok(dir, &["rev-parse", "topic"]);
    let out = arks(dir, &args.split_whitespace().collect::<Vec<_>>());
    let log = ok(dir, &["log", "--format=%s", "topic"]);
    ok(dir, &["reset", "-q", "--hard", &before]);
    let code = out.status.code().unwrap();
    let error = String::from_utf8(out.stderr).unwrap();
    let error = error.lines().find(|line| line.starts_with("fatal:"));
    let words: Vec<_> = log.lines().chain(error).collect();
    format!("{code} {}", words.join(" "))
}

fn rows(dir: &Path, table: &[(&str, &str)]) {
    for (args, expected) in table {
        assert_eq!(row(dir, args), *expected, "{args}");
    }
}

const LEFT_OUT: &str = "0 mine three one";
const BROUGHT_BACK: &str = "0 mine two three one";

#[test]
fn a_commit_that_upstream_took_back_stays_away() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    upstream_took_back(dir);
    rows(
        dir,
        &[
            ("rebase", LEFT_OUT),
            ("rebase -i", LEFT_OUT),
            ("rebase --apply", LEFT_OUT),
            ("rebase --fork-point origin/main", LEFT_OUT),
            ("rebase --fork-point @{u}", LEFT_OUT),
            ("rebase --onto origin/main", LEFT_OUT),
            // A named upstream is taken as it is.
            ("rebase origin/main", BROUGHT_BACK),
            ("rebase @{u}", BROUGHT_BACK),
            ("rebase --no-fork-point", BROUGHT_BACK),
            ("rebase --keep-base", "0 mine two one"),
            ("rebase --keep-base --fork-point origin/main", "0 mine one"),
            // The parent of `mine` is not replayed, so `mine` stays there.
            ("rebase --rebase-merges", "0 mine two one"),
            ("rebase --root", "0 mine two one"),
            (
                "rebase --root --fork-point",
                "128 mine two one fatal: options '--root' and '--fork-point' cannot be used \
                 together",
            ),
            (
                "rebase --fork-point HEAD~1",
                "128 mine two one fatal: No such ref: 'HEAD~1'",
            ),
        ],
    );
}

#[test]
fn the_setting_counts_without_the_option() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    upstream_took_back(dir);
    ok(dir, &["config", "rebase.forkPoint", "true"]);
    rows(
        dir,
        &[("rebase", LEFT_OUT), ("rebase origin/main", BROUGHT_BACK)],
    );
    ok(dir, &["config", "rebase.forkPoint", "false"]);
    rows(
        dir,
        &[("rebase", BROUGHT_BACK), ("rebase --fork-point", LEFT_OUT)],
    );
    ok(dir, &["config", "rebase.forkPoint", "x"]);
    let error = "fatal: bad boolean config value 'x' for 'rebase.forkpoint'";
    let expected = format!("128 mine two one {error}");
    rows(dir, &[("rebase --no-fork-point origin/main", &expected)]);
}

#[test]
fn without_an_entry_every_commit_is_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    upstream_took_back(dir);
    let table = [
        ("rebase", BROUGHT_BACK),
        ("rebase --fork-point", BROUGHT_BACK),
    ];
    // `git reflog expire --expire=all` leaves an empty file.
    let log = dir.join(".git/logs").join(UP);
    fs::write(&log, "").unwrap();
    rows(dir, &table);
    fs::remove_file(log).unwrap();
    rows(dir, &table);
}

#[test]
fn an_own_commit_with_the_same_change_stays() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    upstream_took_back(dir);
    let two = ok(dir, &["rev-parse", "main"]);
    ok(dir, &["reset", "-q", "--hard", "main~1"]);
    commit(dir, "mine");
    ok(dir, &["cherry-pick", &two]);
    rows(dir, &[("rebase", "0 two mine three one")]);
}
