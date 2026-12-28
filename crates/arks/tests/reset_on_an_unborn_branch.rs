//! `reset` on a branch without a commit: nothing is recorded, so everything is unstaged.
//!
//! Cite: <https://git-scm.com/docs/git-reset>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[derive(Clone, Copy, PartialEq)]
enum Branch {
    /// A new repository.
    First,
    /// `checkout --orphan`: another branch has a commit.
    Orphan,
}

/// `a`, `b` and `d/f` are staged; `b` has another edit, `left` is untracked.
fn repository(branch: Branch) -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    fs::create_dir(top.join("d")).unwrap();
    if branch == Branch::Orphan {
        fs::write(top.join("a"), "recorded\n").unwrap();
        git(top, &["add", "a"]);
        git(top, &["commit", "-qm", "one"]);
        git(top, &["checkout", "-q", "--orphan", "new"]);
    }
    for name in ["a", "b", "d/f"] {
        fs::write(top.join(name), "staged\n").unwrap();
    }
    git(top, &["add", "."]);
    fs::write(top.join("b"), "edited later\n").unwrap();
    fs::write(top.join("left"), "untracked\n").unwrap();
    dir
}

/// Run `reset` with both programs: exit code, output, index, files, branches and the
/// history of `HEAD` have to be the same. Returns the exit code and the names in the index.
fn reset(branch: Branch, start: &str, args: &[&str]) -> (Option<i32>, String) {
    let mut seen = Vec::new();
    for program in ["git", ARKS] {
        let dir = repository(branch);
        let top = dir.path();
        let mut all = vec!["reset"];
        all.extend(args);
        let out = run(program, &top.join(start), &all);
        // On Windows a message names the place as `C:/...`.
        let place = top.canonicalize().unwrap().display().to_string();
        let place = match place.strip_prefix(r"\\?\") {
            Some(path) => path.replace('\\', "/"),
            None => place,
        };
        let error = String::from_utf8(out.stderr).unwrap();
        let files: Vec<_> = ["a", "b", "d/f", "left"]
            .iter()
            .map(|name| fs::read_to_string(top.join(name)).ok())
            .collect();
        seen.push((
            out.status.code(),
            String::from_utf8(out.stdout).unwrap(),
            error.replace(&place, "TOP"),
            git(top, &["ls-files", "-s"]),
            files,
            git(top, &["for-each-ref", "--format=%(refname)"]),
            git(top, &["symbolic-ref", "HEAD"]),
            top.join(".git/ORIG_HEAD").exists(),
            git(top, &["ls-files"]),
        ));
    }
    let ours = seen.pop().unwrap();
    assert_eq!(ours, seen[0], "reset {args:?} in {start:?}");
    (ours.0, ours.8)
}

#[test]
fn everything_is_unstaged() {
    for branch in [Branch::First, Branch::Orphan] {
        for args in [
            &[][..],
            &["-q"],
            &["--mixed"],
            &["--"],
            &["HEAD", "--"],
            &["--", "."],
        ] {
            assert_eq!(reset(branch, "", args), (Some(0), String::new()));
        }
        reset(branch, "d", &[]);
        reset(branch, "", &["-N"]);
        reset(branch, "", &["--soft"]);
        reset(branch, "", &["--hard", "HEAD", "--"]);
    }
}

#[test]
fn named_paths_are_unstaged() {
    for branch in [Branch::First, Branch::Orphan] {
        for args in [&["--", "a"][..], &["a"], &["HEAD", "--", "a"], &["-q", "a"]] {
            let (code, index) = reset(branch, "", args);
            assert_eq!((code, index.as_str()), (Some(0), "b\nd/f\n"), "{args:?}");
        }
        reset(branch, "", &["a", "d"]);
        reset(branch, "", &["--", "d"]);
        reset(branch, "", &["--", "*f"]);
        reset(branch, "", &["-N", "--", "a"]);
        reset(branch, "d", &["--", "../a"]);
        let (code, index) = reset(branch, "", &["--", "nothing"]);
        assert_eq!((code, index.as_str()), (Some(0), "a\nb\nd/f\n"));
    }
}

#[test]
fn hard_removes_the_staged_files() {
    for branch in [Branch::First, Branch::Orphan] {
        assert_eq!(
            reset(branch, "", &["--hard"]),
            (Some(0), String::new()),
            "the untracked file stays"
        );
    }
}

#[test]
fn what_needs_a_commit_is_refused() {
    for args in [
        &["--keep"][..],
        &["--merge"],
        &["HEAD"],
        &["--hard", "HEAD"],
        &["nothing"],
        &["HEAD", "a"],
        &["--hard", "--", "a"],
        &["--", "../a"],
    ] {
        let (code, index) = reset(Branch::First, "", args);
        assert_eq!(
            (code, index.as_str()),
            (Some(128), "a\nb\nd/f\n"),
            "{args:?}"
        );
    }
    let (code, index) = reset(Branch::Orphan, "", &["--keep", "main"]);
    assert_eq!((code, index.as_str()), (Some(128), "a\nb\nd/f\n"));
}
