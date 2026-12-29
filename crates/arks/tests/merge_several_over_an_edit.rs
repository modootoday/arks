//! `merge` and `pull` of several branches with an edit that is not staged, compared with git: an
//! edit in a file that the merge writes ends it, and the files are as they were before. So does a
//! conflict with a branch that is not the last one.
//!
//! Cite: git-merge(1), "PRE-MERGE CHECKS", <https://git-scm.com/docs/git-merge>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

type Edit = fn(&Path);

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_EDITOR", ":")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Put `text` into the line `number` of a file.
fn line(dir: &Path, name: &str, number: usize, text: &str) {
    let old = fs::read_to_string(dir.join(name)).unwrap();
    let mut lines: Vec<&str> = old.lines().collect();
    lines[number - 1] = text;
    fs::write(dir.join(name), lines.join("\n") + "\n").unwrap();
}

/// `main` and `a` change `f` and `g` in other lines, `b` has the new file `t`, `c` changes `k`.
fn repository() -> TempDir {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    git(dir, &["init", "-q", "-b", "main"]);
    for name in ["f", "g", "k"] {
        fs::write(dir.join(name), "1\n2\n3\n4\n5\n6\n7\n8\n9\n").unwrap();
    }
    git(dir, &["add", "f", "g", "k"]);
    git(dir, &["commit", "-qm", "base"]);
    git(dir, &["checkout", "-qb", "a"]);
    line(dir, "f", 9, "a");
    line(dir, "g", 9, "a");
    git(dir, &["commit", "-qam", "a"]);
    git(dir, &["checkout", "-qb", "b", "main"]);
    fs::write(dir.join("t"), "t\n").unwrap();
    git(dir, &["add", "t"]);
    git(dir, &["commit", "-qm", "b"]);
    git(dir, &["checkout", "-qb", "c", "main"]);
    line(dir, "k", 9, "c");
    git(dir, &["commit", "-qam", "c"]);
    git(dir, &["checkout", "-q", "main"]);
    line(dir, "f", 1, "own");
    line(dir, "g", 1, "own");
    git(dir, &["commit", "-qam", "own"]);
    outer
}

/// Exit code, the lines that name a file in the way, and what is there after the command.
fn ended(program: &str, edit: Edit, command: &str) -> (Option<i32>, Vec<String>, String) {
    let outer = repository();
    let dir = outer.path();
    edit(dir);
    let out = run(program, dir, &command.split(' ').collect::<Vec<_>>());
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    let why = text.lines().filter(|line| line.starts_with("error: "));
    let mut left = git(dir, &["status", "--porcelain"]);
    left += &git(dir, &["log", "-1", "--format=%s|%P"]);
    left += &git(dir, &["ls-files", "-s"]);
    for name in ["f", "g", "k", "t"] {
        let text = fs::read_to_string(dir.join(name)).ok();
        left += &format!("{name} {text:?}\n");
    }
    (out.status.code(), why.map(str::to_owned).collect(), left)
}

fn edit_f(dir: &Path) {
    line(dir, "f", 5, "edit");
}

fn edit_g(dir: &Path) {
    line(dir, "g", 5, "edit");
}

fn edit_both(dir: &Path) {
    edit_f(dir);
    edit_g(dir);
}

fn edit_k(dir: &Path) {
    line(dir, "k", 5, "edit");
}

#[test]
fn an_edit_in_a_file_that_is_merged_stays() {
    let edits: [(Edit, &str); 3] = [(edit_f, "f"), (edit_g, "g"), (edit_both, "f")];
    for (edit, name) in edits {
        for command in [
            "merge a b",
            "merge b a",
            "merge b c a",
            "merge --no-commit b a",
            "merge --squash b a",
            "merge --no-ff b a",
            "pull -q --no-rebase . b a",
        ] {
            let git = ended("git", edit, command);
            let why = format!("error: Entry '{name}' not uptodate. Cannot merge.");
            assert_eq!((git.0, &git.1), (Some(2), &vec![why]), "{command}");
            assert!(git.2.contains("edit"), "{git:?}");
            assert_eq!(ended(ARKS, edit, command), git, "{command}");
        }
    }
}

/// `k` is written by the merge of `c` alone.
#[test]
fn an_edit_in_a_file_of_one_side_stays() {
    for command in ["merge c b", "merge b c", "merge a b c"] {
        let git = ended("git", edit_k, command);
        assert_eq!(git.0, Some(2), "{command}");
        assert_eq!(ended(ARKS, edit_k, command), git, "{command}");
    }
    // `a` is merged before `c`, and a file that was deleted is not there again.
    let deleted: Edit = |dir| {
        fs::remove_file(dir.join("f")).unwrap();
        edit_k(dir);
    };
    let git = ended("git", deleted, "merge a c");
    assert!(git.2.contains(" D f\n"), "{git:?}");
    assert_eq!(ended(ARKS, deleted, "merge a c"), git);
}

#[test]
fn an_edit_elsewhere_and_a_deleted_file_are_no_obstacle() {
    let deleted: Edit = |dir| fs::remove_file(dir.join("f")).unwrap();
    for (edit, command) in [
        (edit_k as Edit, "merge -q a b"),
        (edit_f, "merge -q b c"),
        (deleted, "merge -q a b"),
        (edit_f, "merge -q --autostash a b"),
        (edit_f, "pull -q --no-rebase --autostash . b a"),
    ] {
        let git = ended("git", edit, command);
        assert_eq!(git.0, Some(0), "{command}: {git:?}");
        assert_eq!(ended(ARKS, edit, command), git, "{command}");
    }
}

/// `x` clashes with `main` in `f`, has the new file `n/n` and takes `g` away, which `main` changed.
fn clash(dir: &Path) {
    git(dir, &["checkout", "-qb", "x", "main~1"]);
    line(dir, "f", 1, "x");
    fs::create_dir(dir.join("n")).unwrap();
    fs::write(dir.join("n/n"), "n\n").unwrap();
    git(dir, &["add", "n/n"]);
    git(dir, &["rm", "-q", "g"]);
    git(dir, &["commit", "-qam", "x"]);
    git(dir, &["checkout", "-q", "main"]);
}

/// After a conflict no other branch is merged, and everything is as before.
#[test]
fn a_conflict_before_the_last_branch_leaves_nothing() {
    let edited: fn(&Path) = |dir| {
        clash(dir);
        edit_k(dir);
    };
    let deleted: fn(&Path) = |dir| {
        clash(dir);
        fs::remove_file(dir.join("f")).unwrap();
    };
    for (state, status) in [
        (clash as fn(&Path), "own|"),
        (edited, " M k\nown|"),
        (deleted, " D f\nown|"),
    ] {
        for command in [
            "merge x b",
            "merge b x a",
            "merge --squash x b",
            "merge --no-commit x b",
            "pull -q --no-rebase . x b",
        ] {
            let git = ended("git", state, command);
            assert_eq!(git.0, Some(2), "{command}");
            assert!(git.2.starts_with(status), "{command}: {git:?}");
            assert_eq!(ended(ARKS, state, command), git, "{command}");
        }
    }
    let last = |program| {
        let (code, _, left) = ended(program, clash, "merge b x");
        let state = left.lines().take_while(|line| !line.contains('|'));
        (code, state.map(str::to_owned).collect::<Vec<_>>())
    };
    assert_eq!(last("git").0, Some(1));
    assert_eq!(last(ARKS), last("git"));
}

#[test]
fn the_strategy_programs_keep_the_edit() {
    for program in ["merge-octopus", "merge-resolve"] {
        let ended = |name: &str| {
            let outer = repository();
            let dir = outer.path();
            let id = |rev: &str| git(dir, &["rev-parse", rev]).trim().to_owned();
            let (base, a, b) = (id("main~1"), id("a"), id("b"));
            edit_f(dir);
            let mut args = vec![program, &base, "--", "HEAD", &a];
            if program == "merge-octopus" {
                args.push(&b);
            }
            let code = run(name, dir, &args).status.code();
            let text = fs::read_to_string(dir.join("f")).unwrap();
            (code, text, git(dir, &["status", "--porcelain"]))
        };
        let git = ended("git");
        assert_eq!(git.0, Some(2), "{program}");
        assert_eq!(ended(ARKS), git, "{program}");
    }
}
