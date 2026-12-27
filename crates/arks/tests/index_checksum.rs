//! The checksum at the end of the index. Zeros (`index.skipHash`) and a wrong one stop no command;
//! only `fsck` names a wrong one.
//!
//! Git behaviour: <https://git-scm.com/docs/git-config>, `index.skipHash`, and git 2.56.1.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn run(dir: &Path, line: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(line.split_whitespace())
        .stdin(Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap()
}

fn ok(dir: &Path, line: &str) -> String {
    let out = run(dir, line);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{line}: {error}");
    String::from_utf8(out.stdout).unwrap()
}

fn write(dir: &Path, name: &str, text: &str) {
    fs::write(dir.join(name), text).unwrap();
}

/// A new repository `name`: `f` is 1 in `HEAD` and 2 in the work tree, `g` is staged,
/// and the branch `side` has neither change.
fn repository(tmp: &Path, name: &str) -> PathBuf {
    let dir = tmp.join(name);
    fs::create_dir(&dir).unwrap();
    ok(&dir, "init -q -b main");
    for (key, value) in [("maintenance.auto", "false"), ("core.autocrlf", "false")] {
        ok(&dir, &format!("config {key} {value}"));
    }
    for text in ["0", "1"] {
        write(&dir, "f", text);
        write(&dir, "g", "0");
        ok(&dir, "add .");
        ok(&dir, &format!("commit -q -m {text}"));
    }
    ok(&dir, "branch side HEAD~1");
    write(&dir, "f", "edited");
    write(&dir, "g", "staged");
    ok(&dir, "add g");
    dir
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Zeros,
    Wrong,
}

fn damage(index: &Path, kind: Kind) {
    let mut bytes = fs::read(index).unwrap();
    let end = bytes.len() - 20;
    match kind {
        Kind::Zeros => bytes[end..].fill(0),
        Kind::Wrong => bytes[end] ^= 1,
    }
    fs::write(index, bytes).unwrap();
}

/// Commands that end with 0 on a good index.
const COMMANDS: &[&str] = &[
    "status --porcelain",
    "diff",
    "diff --cached",
    "ls-files -s",
    "add f",
    "commit -q -m x",
    "commit -q -a -m x",
    "commit -q -m x -- f",
    "rm -q --cached g",
    "mv g h",
    "checkout -q HEAD -- f",
    "checkout -q -f",
    "checkout -q -f side",
    "restore f",
    "restore --staged g",
    "reset -q",
    "reset -q -- g",
    "reset -q --hard",
    "reset -q --hard HEAD~1",
    "reset -q --soft HEAD~1",
    "merge -q HEAD",
    "stash -q",
    "write-tree",
    "read-tree HEAD",
    "update-index --add f",
    "clean -n -q",
    "gc -q",
    "prune",
];

#[test]
fn zeros_or_a_wrong_checksum_stop_no_command() {
    let tmp = tempfile::tempdir().unwrap();
    for (n, line) in COMMANDS.iter().enumerate() {
        let mut ends = Vec::new();
        for kind in [None, Some(Kind::Zeros), Some(Kind::Wrong)] {
            let dir = repository(tmp.path(), &format!("{n}-{}", ends.len()));
            if let Some(kind) = kind {
                damage(&dir.join(".git/index"), kind);
            }
            let out = run(&dir, line);
            assert_eq!(out.status.code(), Some(0), "{line} {kind:?}: {out:?}");
            assert!(out.stderr.is_empty(), "{line} {kind:?}: {out:?}");
            let files = ["f", "g", "h"].map(|name| fs::read(dir.join(name)).ok());
            let entries = ok(&dir, "ls-files -s");
            let tree = ok(&dir, "rev-parse HEAD^{tree}");
            ends.push((out.stdout, files, entries, tree));
        }
        assert_eq!(ends[1], ends[0], "{line}, zeros");
        assert_eq!(ends[2], ends[0], "{line}, wrong");
    }
}

/// `fsck` looks at the indexes of all worktrees.
#[test]
fn only_fsck_names_a_wrong_checksum() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = repository(tmp.path(), "r");
    ok(&dir, "worktree add -q --detach ../linked");
    let linked = tmp.path().join("linked");
    let own = dir.join(".git/index");
    let other = dir.join(".git/worktrees/linked/index");
    let check = |dir: &Path, line: &str| {
        let out = run(dir, line);
        let error = String::from_utf8(out.stderr).unwrap();
        (out.status.code(), error)
    };
    let named = "error: bad index file sha1 signature\nfatal: index file corrupt\n";
    for index in [&own, &other] {
        let good = fs::read(index).unwrap();
        damage(index, Kind::Zeros);
        assert_eq!(check(&dir, "fsck").0, Some(0));
        fs::write(index, &good).unwrap();
        damage(index, Kind::Wrong);
        for place in [&dir, &linked] {
            for line in ["fsck", "fsck --cache HEAD", "fsck --connectivity-only"] {
                assert_eq!(check(place, line), (Some(128), named.into()), "{line}");
            }
            assert_eq!(check(place, "fsck HEAD").0, Some(0));
        }
        fs::write(index, good).unwrap();
    }
    assert_eq!(check(&dir, "fsck").0, Some(0));
}

/// Without an index a file is one that git does not know: `reset --merge` keeps it.
#[test]
fn reset_merge_without_an_index_keeps_an_edited_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = repository(tmp.path(), "r");
    fs::remove_file(dir.join(".git/index")).unwrap();
    let head = ok(&dir, "rev-parse HEAD");
    let out = run(&dir, "reset -q --merge HEAD~1");
    assert_eq!(out.status.code(), Some(128), "{out:?}");
    assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), "edited");
    assert_eq!(ok(&dir, "rev-parse HEAD"), head);
}
