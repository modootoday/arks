//! `format-patch --ignore-if-in-upstream` leaves out what upstream has, and nothing else (#1872).
//! Cite: <https://git-scm.com/docs/git-format-patch> (`--ignore-if-in-upstream`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `at` is the time: the same change made at two times is two commits.
fn run(program: &str, dir: &Path, at: usize, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(
            format!("GIT_{role}_DATE"),
            format!("{} +0000", 1700000000 + at),
        );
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
    let git_at = |at: usize, args: &[&str]| {
        let out = run("git", dir, at, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let git = |args: &[&str]| git_at(0, args);
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "core.autocrlf", "false"]);
    for (at, step) in steps.iter().enumerate() {
        let git = |args: &[&str]| git_at(at, args);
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
        let out = run(
            program,
            dir,
            steps.len(),
            &command.split(' ').collect::<Vec<_>>(),
        );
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

/// `up` and `mine` change the files of the base; every command compares the two.
fn compare(up: &[&str], mine: &[&str], is_same: bool) {
    let base = [
        "write f a\nb\nc\n",
        "write b a\0b",
        "write m x",
        "commit base",
    ];
    let mut steps = base.to_vec();
    steps.push("branch topic");
    steps.extend(up);
    steps.push("checkout -q topic");
    steps.extend(mine);
    let said = both(
        &steps,
        &[
            "format-patch --ignore-if-in-upstream main",
            "clean -fq",
            "rebase main",
        ],
    );
    assert_eq!(said.contains("warning: skipped"), is_same, "{said}");
}

#[test]
fn a_change_of_the_mode_is_a_change() {
    let write = ["write m y", "commit up"];
    compare(&["empty up"], &["mode m"], false);
    compare(&["mode m"], &["mode m", "write f 1", "commit work"], true);
    compare(&["mode m", "write m y", "commit up"], &write, true);
    let new = ["write n n", "commit new"];
    compare(&new, &["write m y", "write n n", "commit mine"], false);
}

#[test]
fn files_without_text_are_compared_by_their_content() {
    let up = ["write b a\0c", "commit up"];
    compare(&up, &up, true);
    let steps = ["write b a\0b", "commit base", "branch topic"];
    let other = ["checkout -q topic", "write b a\0d", "commit mine"];
    let steps = [&steps[..], &up, &other].concat();
    both(&steps, &["format-patch --ignore-if-in-upstream main"]);
}

#[test]
fn whitespace_and_the_place_of_a_change_do_not_count() {
    let up = ["write f a\nsame thing\nc\n", "commit up"];
    compare(&up, &["write f a\nsame  thing\nc\n", "commit mine"], true);
    compare(
        &["write n n", "commit up"],
        &["write n n\n", "commit mine"],
        true,
    );
    compare(
        &["write n ", "commit up"],
        &["write o ", "commit mine"],
        false,
    );
}
