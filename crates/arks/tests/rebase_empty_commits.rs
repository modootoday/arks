//! `rebase` and commits that were empty from the start (#1872), compared with git.
//! Cite: <https://git-scm.com/docs/git-rebase> (`--empty`, `--keep-empty`, `--apply`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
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
        .env("GIT_SEQUENCE_EDITOR", ":")
        .env("GIT_EDITOR", ":")
        .output()
        .unwrap()
}

/// What every command of `commands` said and left, in a repository made with `steps`.
fn result(program: &str, steps: &[&str], commands: &[&str]) -> Vec<String> {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    let git = |args: &[&str]| {
        let out = run("git", dir, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "core.autocrlf", "false"]);
    for step in steps {
        match step.split_once(' ').unwrap() {
            ("empty", name) => drop(git(&["commit", "-q", "--allow-empty", "-m", name])),
            ("commit", name) => {
                git(&["add", "."]);
                git(&["commit", "-q", "-m", name]);
            }
            ("write", what) => {
                let (name, text) = what.split_once(' ').unwrap();
                fs::write(dir.join(name), text).unwrap();
            }
            ("mode", name) => {
                git(&["update-index", "--chmod=+x", name]);
                git(&["commit", "-q", "-m", "mode"]);
                git(&["reset", "-q", "--hard"]);
            }
            _ => drop(git(&step.split(' ').collect::<Vec<_>>())),
        }
    }
    let mut all = Vec::new();
    for command in commands {
        let out = run(program, dir, &command.split(' ').collect::<Vec<_>>());
        all.push(format!("{command}: {:?}", out.status.code()));
        if command.starts_with("rebase") {
            let said = [&out.stdout[..], &out.stderr].concat();
            let said = String::from_utf8_lossy(&said).into_owned();
            let shared = ["fatal: ", "warning: skipped", "dropping ", "Applying: "];
            let shared = |line: &&str| shared.iter().any(|text| line.starts_with(text));
            let lines = said.split(['\n', '\r']).filter(shared);
            all.extend(lines.map(str::to_owned));
        } else {
            all.push(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        all.push(git(&["log", "--all", "HEAD", "--format=%D %H %T %s"]));
        all.push(git(&["status", "--porcelain", "-b"]));
    }
    all
}

fn both(steps: &[&str], commands: &[&str]) -> String {
    let as_git = result("git", steps, commands);
    let as_arks = result(ARKS, steps, commands);
    assert_eq!(as_arks, as_git, "{steps:?} {commands:?}");
    as_git.concat()
}

/// Both sides have a commit without changes.
const BOTH_EMPTY: [&str; 8] = [
    "empty base",
    "branch topic",
    "empty marker",
    "checkout -q topic",
    "empty mine",
    "write f 1",
    "commit work",
    "tag before",
];

/// Only `topic` has one, and a commit whose change `main` has as a part of another.
const ONE_EMPTY: [&str; 13] = [
    "write o o",
    "commit base",
    "branch topic",
    "write p p",
    "write q q",
    "commit both",
    "checkout -q topic",
    "write p p",
    "commit part",
    "empty mine",
    "write f 1",
    "commit work",
    "tag before",
];

#[test]
fn a_commit_that_was_empty_stays() {
    for options in [
        "main",
        "-i main",
        "--keep-empty main",
        "--empty=keep main",
        "--empty=drop main",
        "--reapply-cherry-picks main",
        "--force-rebase main",
        "--onto main main",
        "--root --onto main",
        "--root",
    ] {
        let command = format!("rebase {options}");
        let kept = both(&BOTH_EMPTY, &[&command]);
        let topic = kept.lines().filter(|line| line.ends_with(" mine")).count();
        assert_eq!(topic, 1 + usize::from(options != "--root"), "{kept}");
        both(&ONE_EMPTY, &[&command]);
    }
}

#[test]
fn no_keep_empty_leaves_it_out() {
    for options in [
        "--no-keep-empty main",
        "--no-keep-empty -i main",
        "--no-keep-empty --empty=keep main",
        "--no-keep-empty --reapply-cherry-picks main",
        "--no-keep-empty --root",
        "--no-keep-empty HEAD~2",
        "--no-keep-empty --force-rebase HEAD~2",
    ] {
        let command = format!("rebase {options}");
        both(&BOTH_EMPTY, &[&command]);
        both(&ONE_EMPTY, &[&command]);
    }
    both(&BOTH_EMPTY[..5], &["rebase --no-keep-empty main"]);
}

#[test]
fn an_empty_first_commit_stays() {
    let steps = [
        "empty root",
        "write a a",
        "commit a",
        "checkout -q --orphan other",
        "rm -rfq .",
        "empty mine",
        "write b b",
        "commit b",
    ];
    both(&steps, &["rebase main"]);
    both(&steps, &["rebase --root --onto main"]);
}

#[test]
fn apply_says_nothing_about_a_change_that_is_there() {
    let steps = [
        "write o o",
        "commit base",
        "branch topic",
        "write p p",
        "commit up",
        "checkout -q topic",
        "write p p",
        "commit mine",
        "write f 1",
        "commit work",
    ];
    both(&steps, &["rebase --apply main"]);
}

#[test]
fn nothing_to_replay_is_no_error() {
    let only_empty = &BOTH_EMPTY[..5];
    both(only_empty, &["rebase --no-keep-empty -i main"]);
    both(only_empty, &["rebase -i HEAD"]);
}
