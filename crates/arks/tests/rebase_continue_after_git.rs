//! `rebase --continue` of a rebase that git began (#1551), compared with git.
//! Cite: <https://git-scm.com/docs/git-rebase> (`--continue`, interactive mode).
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, todo: &str, editor: &str, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_SEQUENCE_EDITOR", todo)
        .env("GIT_EDITOR", editor)
        .output()
        .unwrap()
}

/// Git stops in a rebase of three commits with the list that `todo` makes; then the files get
/// new text, and `program` goes on.
fn result(program: &str, todo: &str, editor: &str, files: &[&str]) -> (Option<i32>, String) {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    let git = |args: &[&str]| run("git", dir, todo, editor, args);
    git(&["init", "-q", "-b", "main"]);
    let mut all = String::new();
    for name in ["one", "two", "three", "four"] {
        all = format!("{all}{name}\n");
        fs::write(dir.join("all"), &all).unwrap();
        fs::write(dir.join(name), name).unwrap();
        git(&["add", "all", name]);
        assert!(git(&["commit", "-qm", name]).status.success());
    }
    git(&["rebase", "-i", "HEAD~3"]);
    assert!(dir.join(".git/rebase-merge").is_dir(), "no stop: {todo}");
    for name in files {
        fs::write(dir.join(name), "new\n").unwrap();
        git(&["add", name]);
    }
    let code = run(program, dir, todo, "true", &["rebase", "--continue"]);
    let log = git(&["log", "-p", "--format=%an %ad%n%B"]).stdout;
    let mut log = String::from_utf8_lossy(&log).into_owned();
    let is_stopped = dir.join(".git/rebase-merge").exists();
    log.push_str(&format!("stopped: {is_stopped}"));
    (code.status.code(), log)
}

fn both(todo: &str, editor: &str, files: &[&str]) {
    let as_git = result("git", todo, editor, files);
    assert_eq!(result(ARKS, todo, editor, files), as_git, "{todo}");
}

#[test]
fn what_is_staged_at_an_edit_goes_into_its_commit() {
    both("sed -i.old 1s/pick/edit/", "true", &["two"]);
    both("sed -i.old 1s/pick/edit/", "true", &[]);
    both("sed -i.old 1s/pick/edit/", "true", &["new"]);
    both("sed -i.old 1s/pick/reword/", "false", &["new"]);
}

#[test]
fn a_squash_that_stopped_melds() {
    for step in ["fixup", "squash", "fixup -C", "edit", "reword"] {
        both(
            &format!("sed -i.old -e 2d -e '3s/pick/{step}/'"),
            "true",
            &["all"],
        );
    }
}
