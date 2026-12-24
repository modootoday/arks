//! The closing summary of a `merge`, a `pull` and a `request-pull` that changes, adds or
//! removes the entry of a submodule whose commits are not in this repository, against stock
//! git. Skipped when `git` is not on PATH.

use std::path::Path;
use std::process::{Command, Output};

const FIRST: &str = "1234567890123456789012345678901234567890";
const SECOND: &str = "2234567890123456789012345678901234567890";

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    command.args(args).current_dir(dir);
    command.env("ARKS_PERSONALITY", "git").env("LC_ALL", "C");
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "A");
        command.env(format!("GIT_{who}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{who}_DATE"), "1500000000 +0000");
    }
    command.output().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// One commit with `f` and, when given, an entry for the submodule `m`.
fn commit(dir: &Path, name: &str, submodule: Option<&str>) {
    std::fs::write(dir.join("f"), format!("{name}\n")).unwrap();
    git(dir, &["add", "f"]);
    match submodule {
        Some(id) => git(
            dir,
            &["update-index", "--add", "--cacheinfo", "160000", id, "m"],
        ),
        None => git(dir, &["update-index", "--force-remove", "m"]),
    };
    git(dir, &["commit", "-qm", name]);
}

/// What a command answers in a repository of its own, and what it leaves there. With `own`, our
/// side has a commit too, so that the merge is no fast-forward.
fn answer(
    program: &str,
    args: &[&str],
    old: Option<&str>,
    new: Option<&str>,
    own: bool,
) -> [String; 4] {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    git(dir, &["init", "-q", "-b", "main"]);
    commit(dir, "old", old);
    git(dir, &["branch", "old"]);
    commit(dir, "new", new);
    git(dir, &["branch", "new"]);
    git(dir, &["reset", "-q", "--hard", "old"]);
    if own {
        std::fs::write(dir.join("g"), "own\n").unwrap();
        git(dir, &["add", "g"]);
        git(dir, &["commit", "-qm", "own"]);
    }
    let out = run(program, dir, args);
    [
        format!(
            "{:?} {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ),
        String::from_utf8(out.stdout).unwrap(),
        git(dir, &["log", "--format=%s %T %p", "main"]),
        git(dir, &["ls-files", "-s"]) + &git(dir, &["status", "--short"]),
    ]
}

const MERGE: &[&str] = &["merge", "--no-edit", "new"];
const PULL: &[&str] = &["pull", "--no-rebase", "--no-edit", ".", "new"];

/// `line` is a line that the summary of git must have.
fn compare(args: &[&str], old: Option<&str>, new: Option<&str>, own: bool, line: &str) {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let expected = answer("git", args, old, new, own);
    assert!(expected[0].starts_with("Some(0) "), "{}", expected[0]);
    assert!(expected[1].contains(line), "{}", expected[1]);
    let actual = answer(env!("CARGO_BIN_EXE_arks"), args, old, new, own);
    assert_eq!(actual, expected, "{args:?}, {old:?} to {new:?}");
}

#[test]
fn a_fast_forward_counts_the_entry_of_a_submodule_as_git_does() {
    for args in [MERGE, PULL] {
        compare(args, Some(FIRST), Some(SECOND), false, " m | 2 +-\n");
        compare(args, None, Some(FIRST), false, " create mode 160000 m\n");
        compare(args, Some(FIRST), None, false, " delete mode 160000 m\n");
    }
}

#[test]
fn a_real_merge_counts_an_added_submodule_as_git_does() {
    for args in [MERGE, PULL] {
        compare(args, None, Some(FIRST), true, " create mode 160000 m\n");
    }
}

#[test]
fn request_pull_counts_the_entry_of_a_submodule_as_git_does() {
    let args = &["request-pull", "old", ".", "new"];
    compare(args, Some(FIRST), Some(SECOND), false, " m | 2 +-\n");
}
