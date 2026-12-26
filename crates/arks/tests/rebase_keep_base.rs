//! `rebase --keep-base` and `--onto a...b` need exactly one merge base, and `--autostash` when
//! there is nothing to do (#1653), compared with git.
//! Cite: <https://git-scm.com/docs/git-rebase> (`--keep-base`, `--onto`, `--autostash`).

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
        .output()
        .unwrap()
}

/// What a program did: its exit code, the lines that both write, HEAD, the branches with their
/// files, the work tree and the stash.
fn result(program: &str, steps: &[&str], args: &[&str]) -> Vec<String> {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    let git = |args: &[&str]| {
        let out = run("git", dir, args);
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "core.autocrlf", "false"]);
    for step in steps {
        match step.split_once(' ') {
            Some(("commit", name)) => {
                fs::write(dir.join(name), name).unwrap();
                git(&["add", name]);
                git(&["commit", "-qm", name]);
            }
            Some(("edit", name)) => fs::write(dir.join(name), "edit\n").unwrap(),
            _ => drop(git(&step.split(' ').collect::<Vec<_>>())),
        }
    }
    let out = run(program, dir, args);
    let said = [&out.stdout[..], &out.stderr].concat();
    let said = String::from_utf8_lossy(&said).into_owned();
    let mut all = vec![format!("{:?}", out.status.code())];
    let shared = [
        "fatal: ",
        "error: ",
        "Created autostash",
        "Applied autostash",
        "Current branch",
    ];
    for text in shared {
        let lines = said
            .split(['\n', '\r'])
            .filter(|line| line.starts_with(text));
        // The name of the edits differs from run to run.
        all.extend(lines.map(|line| match text {
            "Created autostash" => text.to_owned(),
            _ => line.to_owned(),
        }));
    }
    all.push(git(&["log", "--all", "--format=%D %T %s"]));
    all.push(git(&["status", "--porcelain", "-b"]));
    all.push(git(&["stash", "list", "--format=%gs"]));
    all
}

fn both(steps: &[&str], args: &[&str]) -> Vec<String> {
    let as_git = result("git", steps, args);
    assert_eq!(result(ARKS, steps, args), as_git, "{steps:?} {args:?}");
    as_git
}

/// `t` and `main` have merged each other: two merge bases.
const CROSSED: [&str; 11] = [
    "commit a",
    "checkout -q -b t",
    "commit x",
    "checkout -q main",
    "commit y",
    "branch before",
    "merge -q --no-edit t",
    "checkout -q t",
    "merge -q --no-edit before",
    "commit z",
    "branch other main",
];

#[test]
fn several_merge_bases_are_refused() {
    let as_git = both(&CROSSED, &["rebase", "--keep-base", "main"]);
    let words = "fatal: 'main': need exactly one merge base with branch";
    assert_eq!(as_git[..2], ["Some(128)", words]);
    both(&CROSSED, &["rebase", "--onto", "main...t", "main"]);
    both(&CROSSED, &["rebase", "--onto", "main...", "main"]);
    let edited = [&CROSSED[..], &["edit a"]].concat();
    both(&edited, &["rebase", "--keep-base", "--autostash", "main"]);
    let elsewhere = [&CROSSED[..], &["checkout -q other"]].concat();
    both(&elsewhere, &["rebase", "--keep-base", "main", "t"]);
    both(&elsewhere, &["rebase", "--onto", "main...t", "main", "t"]);
    let tracking = [&CROSSED[..], &["branch -q -u main"]].concat();
    both(&tracking, &["rebase", "--keep-base"]);
}

#[test]
fn no_merge_base_is_refused() {
    let steps = ["commit a", "checkout -q --orphan o", "commit b"];
    both(&steps, &["rebase", "--keep-base", "main"]);
}

#[test]
fn one_merge_base_is_kept() {
    let steps = [
        "commit a",
        "checkout -q -b t",
        "commit x",
        "commit z",
        "checkout -q main",
        "commit y",
        "cherry-pick t",
    ];
    for args in [
        &["rebase", "--keep-base", "main", "t"][..],
        &["rebase", "--keep-base", "--no-ff", "main", "t"],
        &["rebase", "--onto", "main...t", "main", "t"],
        &["rebase", "main", "t"],
    ] {
        both(&steps, args);
    }
}

#[test]
fn edits_are_set_aside_when_there_is_nothing_to_do() {
    let steps = ["commit a", "checkout -q -b u", "commit b", "edit a"];
    let as_git = both(&steps, &["rebase", "--autostash", "main"]);
    let words = [
        "Created autostash",
        "Applied autostash.",
        "Current branch u is up to date.",
    ];
    assert_eq!(as_git[1..4], words);
    both(&steps, &["rebase", "-q", "--autostash", "main"]);
    both(&steps[..3], &["rebase", "--autostash", "main"]);
}
