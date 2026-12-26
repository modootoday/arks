//! A merge of two branches that merged each other, after both renamed the same file.
//!
//! "When there are more than one common ancestors that can be used for 3-way merge, it creates
//! a merged tree of the common ancestors and uses that as the reference tree for the 3-way
//! merge" (<https://git-scm.com/docs/git-merge>). The renamed file is in that tree under both
//! new names. The expected values are those of git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    command.args(args).current_dir(root);
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "T");
        command.env(format!("GIT_{who}_EMAIL"), "t@example.com");
        command.env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_CONFIG_GLOBAL", root.join("no-config"));
    command.env("ARKS_PERSONALITY", "git");
    command.output().unwrap()
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Twelve lines. `changes` gives some of them another text, as in `3=word 9=word`; `own` is a
/// file that has nothing in common with the others.
fn text(changes: &str) -> String {
    let changed = |n: usize| {
        let mut all = changes.split(' ').filter_map(|c| c.split_once('='));
        all.find(|(line, _)| *line == n.to_string())
    };
    let line = |n| match changed(n) {
        _ if changes == "own" => format!("another file, {n}\n"),
        Some((_, word)) => format!("{word} {n}\n"),
        None => format!("line {n}\n"),
    };
    (1..=12).map(line).collect()
}

/// Files to write and files to delete.
type Change = (
    &'static [(&'static str, &'static str)],
    &'static [&'static str],
);

fn commit(root: &Path, message: &str, (files, gone): Change) {
    for name in gone {
        ok(root, &["rm", "-q", name]);
    }
    for (name, changes) in files {
        fs::write(root.join(name), text(changes)).unwrap();
        ok(root, &["add", name]);
    }
    ok(root, &["commit", "-q", "--allow-empty", "-m", message]);
}

/// All branches start with the file `a`. `main` and `side` make one commit each, and a third
/// branch too when it is given. Then `main` and `side` merge all of them, keep their own files,
/// and make one more commit.
struct State {
    name: &'static str,
    first: [Change; 2],
    third: Option<Change>,
    next: [Change; 2],
    stages: &'static [&'static str],
}

const NOTHING: Change = (&[], &[]);
const TO_N: Change = (&[("n", "")], &["a"]);
const TO_E: Change = (&[("e", "")], &["a"]);
/// Each side changes its file.
const BOTH_CHANGE: [Change; 2] = [(&[("n", "3=main")], &[]), (&[("e", "9=side")], &[])];

const STATES: [State; 8] = [
    State {
        name: "one deletes its file, the other moves its own there and changes it",
        first: [TO_N, TO_E],
        third: None,
        next: [(&[], &["n"]), (&[("n", "3=side")], &["e"])],
        stages: &["n 1", "n 3"],
    },
    State {
        name: "each changes its file",
        first: [TO_N, TO_E],
        third: None,
        next: BOTH_CHANGE,
        stages: &["e 1", "e 3", "n 1", "n 2"],
    },
    State {
        name: "changed with the rename and not after that",
        first: [(&[("n", "1=main")], &["a"]), (&[("e", "12=side")], &["a"])],
        third: None,
        next: [NOTHING, NOTHING],
        stages: &["e 1", "e 3", "n 1", "n 2"],
    },
    State {
        name: "the same line changed with the rename",
        first: [(&[("n", "1=main")], &["a"]), (&[("e", "1=side")], &["a"])],
        third: None,
        next: [NOTHING, NOTHING],
        stages: &["e 1", "e 3", "n 1", "n 2"],
    },
    State {
        name: "the other side has a file of its own at the new name",
        first: [TO_N, (&[("e", ""), ("n", "own")], &["a"])],
        third: None,
        next: BOTH_CHANGE,
        stages: &["e 1", "e 3", "n 1", "n 2", "n 3"],
    },
    State {
        name: "one deleted the file that the other renamed",
        first: [(&[], &["a"]), TO_E],
        third: None,
        next: [NOTHING, (&[("e", "9=side")], &[])],
        stages: &["e 1", "e 3"],
    },
    State {
        name: "three merge bases, the third changed the file",
        first: [TO_N, TO_E],
        third: Some((&[("a", "5=third")], &[])),
        next: BOTH_CHANGE,
        stages: &["e 1", "e 3", "n 1", "n 2"],
    },
    State {
        name: "three merge bases, the third deleted the file",
        first: [TO_N, TO_E],
        third: Some((&[], &["a"])),
        next: BOTH_CHANGE,
        stages: &["e 1", "e 3", "n 1", "n 2"],
    },
];

fn repository(root: &Path, state: &State) {
    ok(root, &["init", "-q", "-b", "main"]);
    // git 2.56.1 goes on with it after `commit` has ended, and its lock file comes and goes
    // while the repository is copied.
    ok(root, &["config", "maintenance.auto", "false"]);
    commit(root, "base", (&[("a", "")], &[]));
    ok(root, &["branch", "side"]);
    ok(root, &["branch", "third"]);
    commit(root, "main", state.first[0]);
    ok(root, &["tag", "one"]);
    ok(root, &["checkout", "-q", "side"]);
    commit(root, "side", state.first[1]);
    ok(root, &["tag", "two"]);
    if let Some(change) = state.third {
        ok(root, &["checkout", "-q", "third"]);
        commit(root, "third", change);
    }
    for (branch, other, change) in [
        ("side", "one", state.next[1]),
        ("main", "two", state.next[0]),
    ] {
        ok(root, &["checkout", "-q", branch]);
        let mut args = vec!["merge", "-q", "-s", "ours", "-m", "all", other];
        if state.third.is_some() {
            args.push("third");
        }
        ok(root, &args);
        commit(root, "next", change);
    }
    let bases = ok(root, &["merge-base", "--all", "main", "side"]);
    let expected = 2 + usize::from(state.third.is_some());
    assert_eq!(bases.lines().count(), expected, "{}", state.name);
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            let from = entry.path();
            fs::copy(&from, target).unwrap_or_else(|error| panic!("{}: {error}", from.display()));
        }
    }
}

#[test]
fn a_file_that_both_sides_renamed_is_in_the_merged_base() {
    let git = Command::new("git").arg("--version").output().is_ok();
    for state in &STATES {
        let dir = TempDir::new().unwrap();
        let start = dir.path().join("start");
        fs::create_dir(&start).unwrap();
        repository(&start, state);
        for (at, args) in [
            &["merge", "--no-edit", "side"][..],
            &["pull", "-q", "--no-rebase", "--no-edit", ".", "side"],
            &["merge-tree", "--write-tree", "main", "side"],
        ]
        .into_iter()
        .enumerate()
        {
            for (program, short) in [("git", "git"), (ARKS, "arks")] {
                if program == "git" && !git {
                    continue;
                }
                let root = dir.path().join(format!("{short}-{at}"));
                copy(&start, &root);
                let out = run(program, &root, args);
                let name = format!("{short}, {}, {args:?}: {out:?}", state.name);
                assert_eq!(out.status.code(), Some(1), "{name}");
                let list = match args[0] {
                    "merge-tree" => String::from_utf8(out.stdout).unwrap(),
                    _ => ok(&root, &["ls-files", "-s"]),
                };
                let stages: Vec<String> = list
                    .lines()
                    .filter_map(|line| line.split_once('\t'))
                    .map(|(entry, path)| format!("{path} {}", entry.rsplit(' ').next().unwrap()))
                    .collect();
                assert_eq!(stages, state.stages, "{name}");
            }
        }
    }
}
