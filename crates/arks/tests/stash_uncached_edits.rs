//! `git stash push` after `git rm --cached`: git-stash(1). Each case runs in a new
//! repository, and with stock git as well where it is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Stash Tester")
        .env("GIT_AUTHOR_EMAIL", "stash@example.com")
        .env("GIT_COMMITTER_NAME", "Stash Tester")
        .env("GIT_COMMITTER_EMAIL", "stash@example.com")
        .output()
        .expect("spawn")
}

/// What a command prints; empty when it is refused.
fn said(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&run(ARKS, root, args).stdout).into_owned()
}

#[derive(Debug, PartialEq)]
struct After {
    accepted: bool,
    /// `x` and `d/x` in the work tree, in the entry, and among its untracked files.
    files: [Option<String>; 2],
    recorded: [String; 2],
    untracked: [String; 2],
    index: String,
    /// The files after `stash pop`.
    popped: [Option<String>; 2],
}

/// `x` and `d/x` are out of the index and edited; `y` is edited.
fn push_by(program: &str, options: &[&str]) -> After {
    let tmp = TempDir::new().unwrap();
    let root = &tmp.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    said(root, &["init", "-q", "-b", "main", "."]);
    let write = |names: &[&str], text: &str| {
        for name in names {
            fs::write(root.join(name), text).unwrap();
        }
    };
    write(&["x", "d/x", "y"], "one\n");
    said(root, &["add", "."]);
    said(root, &["commit", "-q", "-m", "one"]);
    said(root, &["rm", "-q", "--cached", "x", "d/x"]);
    write(&["x", "d/x", "y"], "mine\n");
    let accepted = run(program, root, &[&["stash", "push"], options].concat());
    let names = ["x", "d/x"];
    let show = |rev: &str, name: &str| said(root, &["show", &format!("{rev}:{name}")]);
    let files = || names.map(|name| fs::read_to_string(root.join(name)).ok());
    let mut after = After {
        accepted: accepted.status.success(),
        files: files(),
        recorded: names.map(|name| show("stash", name)),
        untracked: names.map(|name| show("stash^3", name)),
        index: said(root, &["ls-files", "-s"]),
        popped: [None, None],
    };
    run(program, root, &["stash", "pop"]);
    after.popped = files();
    after
}

#[test]
fn an_edit_of_a_file_out_of_the_index_is_recorded() {
    for options in [
        &[][..],
        &["-k"],
        &["-u"],
        &["-u", "-k"],
        &["--", "."],
        &["-u", "--", "."],
    ] {
        let arks = push_by(ARKS, options);
        assert_eq!(arks.recorded, ["mine\n", "mine\n"], "{options:?}");
        if Command::new("git").arg("--version").output().is_ok() {
            assert_eq!(arks, push_by("git", options), "git: {options:?}");
        }
    }
}
