//! Commands that work on the files of a work tree, in a bare repository and in a git
//! directory: they end with git's error and change nothing. With `GIT_WORK_TREE` they work.
//!
//! Primary: <https://git-scm.com/docs/gitglossary> (`bare repository`),
//! <https://git-scm.com/docs/git#Documentation/git.txt---work-treepath>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const REFUSED: &str = "fatal: this operation must be run in a work tree\n";

fn run(program: &str, at: &Path, vars: &[(&str, &Path)], args: &[&str]) -> Output {
    let mut command = Command::new(program);
    command.current_dir(at).args(args).env_remove("GIT_DIR");
    for name in ["GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "A");
        command.env(format!("GIT_{who}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    command.env("GIT_CONFIG_NOSYSTEM", "1").env("LC_ALL", "C");
    command.env("GIT_CONFIG_GLOBAL", at.join("no such file"));
    command.env("ARKS_PERSONALITY", "git");
    command.envs(vars.iter().copied());
    command.output().unwrap()
}

fn git(at: &Path, args: &[&str]) -> String {
    let out = run("git", at, &[], args);
    let error = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "git {args:?}: {error}");
    String::from_utf8(out.stdout).unwrap()
}

/// `r` with two commits, the bare repository `b.git` made of it, and its linked work tree `l`.
fn repositories() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path();
    fs::create_dir(top.join("r")).unwrap();
    let r = top.join("r");
    git(&r, &["init", "-q", "-b", "main"]);
    // git 2.56 goes on with its maintenance after `commit` has ended.
    git(&r, &["config", "maintenance.auto", "false"]);
    fs::write(r.join("f"), "one\n").unwrap();
    git(&r, &["add", "f"]);
    git(&r, &["commit", "-qm", "one"]);
    git(&r, &["branch", "old"]);
    fs::write(r.join("f"), "two\n").unwrap();
    fs::write(r.join("g"), "new\n").unwrap();
    git(&r, &["add", "f", "g"]);
    git(&r, &["commit", "-qm", "two"]);
    git(top, &["clone", "-q", "--bare", "r", "b.git"]);
    git(
        &top.join("b.git"),
        &["worktree", "add", "-q", "../l", "old"],
    );
    dir
}

/// Refs, `HEAD`, and which of the files that a command leaves behind are there.
fn state(top: &Path) -> Vec<String> {
    let mut seen = Vec::new();
    for dir in ["b.git", "r/.git"] {
        let dir = top.join(dir);
        seen.push(git(&dir, &["for-each-ref"]));
        for name in ["HEAD", "config"] {
            seen.push(fs::read_to_string(dir.join(name)).unwrap());
        }
        for name in [
            "index",
            "MERGE_HEAD",
            "ORIG_HEAD",
            "rebase-apply",
            "info/sparse-checkout",
        ] {
            seen.push(format!("{name} {}", dir.join(name).exists()));
        }
    }
    seen
}

/// Run in every place without a work tree; `want` is the exit code and the error.
fn refused(args: &[&str], want: (i32, &str)) {
    let dir = repositories();
    let top = dir.path();
    let before = state(top);
    for place in [
        "b.git",
        "b.git/refs",
        "r/.git",
        "r/.git/refs",
        "b.git/worktrees/l",
    ] {
        let out = run(ARKS, &top.join(place), &[], args);
        let error = String::from_utf8(out.stderr).unwrap();
        let output = String::from_utf8(out.stdout).unwrap();
        let got = (out.status.code(), output.as_str(), error.as_str());
        assert_eq!(got, (Some(want.0), "", want.1), "{args:?} in {place}");
        assert_eq!(state(top), before, "{args:?} in {place}");
    }
}

#[test]
fn commit_records_nothing() {
    for args in [
        &["commit", "-m", "x"][..],
        &["commit", "-a", "-m", "x"],
        &["commit", "--amend", "-m", "x"],
        &["commit", "--amend", "--no-edit"],
        &["commit", "--allow-empty", "-m", "x"],
        &["commit", "-m", "-h"],
    ] {
        refused(args, (128, REFUSED));
    }
}

/// Before they look at their arguments, and where there is nothing to do.
#[test]
fn other_commands_change_nothing() {
    for args in [
        &["add", "f"][..],
        &["am"],
        &["checkout", "main"],
        &["checkout", "-b", "n"],
        &["cherry-pick", "old"],
        &["clean", "-fdx"],
        &["merge", "old"],
        &["mv", "f", "h"],
        &["pull"],
        &["rebase", "old"],
        &["restore", "f"],
        &["revert", "--no-edit", "HEAD"],
        &["sparse-checkout", "init"],
        &["stash", "list"],
        &["status"],
        &["switch", "-c", "n"],
        &["switch", "--no-such-option"],
        // With some of their options only.
        &["diff"],
        &["grep", "one"],
        &["ls-files", "-o"],
        &["read-tree", "-m", "-u", "HEAD"],
        &["reset", "--hard"],
        &["update-index", "--refresh"],
    ] {
        refused(args, (128, REFUSED));
    }
    for name in ["submodule", "mergetool"] {
        let text = format!("fatal: git-{name} cannot be used without a working tree.\n");
        refused(&[name], (1, &text));
    }
}

/// `status --forge-only`, `mergetool --tool-help` and `submodule --help` read no file.
#[test]
fn some_arguments_need_no_work_tree() {
    let dir = repositories();
    for args in [
        ["mergetool", "--tool-help"],
        ["status", "--forge-only"],
        ["submodule", "--help"],
    ] {
        let out = run(ARKS, &dir.path().join("b.git"), &[], &args);
        let error = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!error.contains("work"), "{args:?}: {error}");
    }
}

#[test]
fn the_usage_needs_no_work_tree() {
    let dir = repositories();
    let out = run(ARKS, &dir.path().join("b.git"), &[], &["commit", "-h"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8(out.stdout).unwrap().contains("commit"));
}

/// A bare repository with a work tree given for the command, a git directory named from
/// outside, and a linked work tree.
#[test]
fn a_given_work_tree_counts() {
    let dir = repositories();
    let top = dir.path();
    let files = top.join("files");
    fs::create_dir(&files).unwrap();
    fs::write(files.join("f"), "three\n").unwrap();
    fs::write(top.join("l/f"), "three\n").unwrap();
    fs::write(top.join("r/f"), "three\n").unwrap();
    let (bare, usual) = (top.join("b.git"), top.join("r/.git"));
    let given = [
        ("GIT_DIR", bare.as_path()),
        ("GIT_WORK_TREE", files.as_path()),
    ];
    for (at, vars, args) in [
        // A bare repository has no index yet.
        (files.as_path(), &given[..], &["add", "f"][..]),
        (top, &given[..], &["commit", "-qm", "three"]),
        (
            &files,
            &[("GIT_DIR", usual.as_path())],
            &["commit", "-qam", "three"],
        ),
        (&top.join("l"), &[], &["commit", "-qam", "three"]),
        (
            &bare,
            &[("GIT_WORK_TREE", files.as_path())],
            &["status", "--short"],
        ),
    ] {
        let out = run(ARKS, at, vars, args);
        let error = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(0), "{args:?} in {at:?}: {error}");
    }
    assert_eq!(git(&bare, &["show", "main:f"]), "three\n");
    assert_eq!(git(&bare, &["show", "old:f"]), "three\n");
    assert_eq!(git(&usual, &["show", "main:f"]), "three\n");
}

/// `grep` and `ls-files` read the index, and `grep` a commit, where there is no work tree, and
/// where `core.worktree` names a missing directory.
#[test]
fn the_index_and_a_commit_are_read() {
    let dir = repositories();
    let (bare, usual) = (dir.path().join("b.git"), dir.path().join("r/.git"));
    let gone = dir.path().join("gone");
    fs::create_dir_all(gone.join("d")).unwrap();
    git(&gone, &["init", "-q"]);
    git(&gone, &["config", "maintenance.auto", "false"]);
    fs::write(gone.join("d/f"), "two\n").unwrap();
    git(&gone, &["add", "d/f"]);
    git(&gone, &["commit", "-qm", "one"]);
    git(&gone, &["config", "core.worktree", "/no/such/directory"]);
    for at in [&bare, &usual] {
        fs::write(at.join("own"), "own\n").unwrap();
    }
    for (at, args) in [
        (&bare, &["grep", "two", "HEAD"][..]),
        (&bare, &["grep", "-n", "one", "old", "--", "f"]),
        (&bare, &["grep", "new", "HEAD", "--", "f"]),
        (&bare, &["grep", "--cached", "two"]),
        (&usual, &["grep", "--cached", "two"]),
        (&usual.join("refs"), &["grep", "new", "HEAD", "--", "g"]),
        (&usual, &["grep", "two"]),
        (&bare, &["ls-files"]),
        (&bare, &["ls-files", "--error-unmatch", "f"]),
        (&usual, &["ls-files"]),
        (&usual, &["ls-files", "-s"]),
        (&usual.join("refs"), &["ls-files", "--error-unmatch", "f"]),
        (&usual, &["ls-files", "-o"]),
        (&usual, &["ls-files", "-m"]),
        (&usual, &["ls-files", "--eol"]),
        (&bare, &["grep", "--untracked", "own"]),
        (&usual, &["grep", "--untracked", "own"]),
        (&usual, &["grep", "--no-index", "--exclude-standard", "own"]),
        (&usual, &["grep", "--cached", "--untracked", "two"]),
        (&gone, &["ls-files"]),
        (&gone, &["ls-files", "-s"]),
        (&gone, &["ls-files", "-m"]),
        (&gone, &["grep", "two"]),
        (&gone, &["grep", "two", "HEAD"]),
        (&gone, &["grep", "--cached", "two"]),
        (&gone.join("d"), &["ls-files"]),
        (&gone.join("d"), &["grep", "two", "HEAD"]),
    ] {
        let (ours, theirs) = (run(ARKS, at, &[], args), run("git", at, &[], args));
        let shown = |out: &Output| {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            (out.status.code(), text)
        };
        assert_eq!(shown(&ours), shown(&theirs), "{args:?} in {at:?}");
    }
}
