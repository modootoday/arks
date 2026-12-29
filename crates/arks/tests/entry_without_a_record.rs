//! An entry of the index without the size and the times of its file, as `read-tree HEAD` leaves it.
//! `read-tree -m` and `apply --index` do not look into the file: they stop until
//! `update-index --refresh` has recorded it.
//!
//! Cite: <https://git-scm.com/docs/git-read-tree> ("Two Tree Merge"),
//! <https://git-scm.com/docs/git-apply> (`--index`),
//! <https://git-scm.com/docs/git-update-index> (`--refresh`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const STOCK_GIT_CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", STOCK_GIT_CONFIG)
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

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    out.stdout
}

/// `other` has another `a`, and `p` is the patch to it. The files are those of `main`, with the
/// line ends `end`, and no entry has a record.
fn setup(dir: &Path, end: &str) {
    fs::create_dir(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    let autocrlf = if end == "\n" { "false" } else { "true" };
    git(dir, &["config", "core.autocrlf", autocrlf]);
    fs::write(dir.join("a"), format!("one{end}")).unwrap();
    fs::write(dir.join("k"), format!("k{end}")).unwrap();
    git(dir, &["add", "a", "k"]);
    git(dir, &["commit", "-qm", "one"]);
    git(dir, &["checkout", "-qb", "other"]);
    fs::write(dir.join("a"), format!("other{end}")).unwrap();
    git(dir, &["commit", "-qam", "other"]);
    git(dir, &["checkout", "-q", "main"]);
    let patch = git(dir, &["diff", "main", "other"]);
    fs::write(dir.join(".git/p"), patch).unwrap();
    git(dir, &["read-tree", "HEAD"]);
}

/// The exit code of `args`, and the file `a` and the index after it.
fn outcome(program: &str, end: &str, first: &[&[&str]], args: &[&str]) -> (Option<i32>, String) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("r");
    setup(&dir, end);
    for args in first {
        let out = run(program, &dir, args);
        assert!(out.status.success(), "{program} {args:?}: {out:?}");
    }
    let code = run(program, &dir, args).status.code();
    let a = fs::read_to_string(dir.join("a")).unwrap();
    let index = String::from_utf8(git(&dir, &["ls-files", "-s"])).unwrap();
    (code, a + &index)
}

fn has_stock_git() -> bool {
    let is_there = Command::new("git").arg("--version").output().is_ok();
    if !is_there {
        eprintln!("stock git not installed: skipped");
    }
    is_there
}

/// Runs `args` with both programs. Tells the exit code.
fn both(end: &str, first: &[&[&str]], args: &[&str]) -> Option<i32> {
    let arks = outcome(ARKS, end, first, args);
    let stock = outcome("git", end, first, args);
    assert_eq!(arks, stock, "{end:?} {first:?} {args:?}");
    arks.0
}

const COMMANDS: [(&[&str], i32); 6] = [
    (&["read-tree", "-m", "HEAD", "other"], 128),
    (&["read-tree", "-m", "-u", "HEAD", "other"], 128),
    (&["read-tree", "-m", "-u", "HEAD", "HEAD", "other"], 128),
    (&["apply", "--index", ".git/p"], 1),
    (&["apply", "--index", "--check", ".git/p"], 1),
    (&["apply", "--3way", ".git/p"], 1),
];

#[test]
fn a_file_without_a_record_is_not_up_to_date() {
    if !has_stock_git() {
        return;
    }
    for end in ["\n", "\r\n"] {
        for (args, code) in COMMANDS {
            assert_eq!(both(end, &[], args), Some(code), "{end:?} {args:?}");
        }
    }
}

#[test]
fn a_refresh_records_it() {
    if !has_stock_git() {
        return;
    }
    for end in ["\n", "\r\n"] {
        for (args, _) in COMMANDS {
            let first: [&[&str]; 1] = [&["update-index", "--refresh"]];
            assert_eq!(both(end, &first, args), Some(0), "{end:?} {args:?}");
        }
    }
}

/// The entries that do not change need no file, and `--reset` and `--cached` do not ask for one.
#[test]
fn other_entries_do_not_matter() {
    if !has_stock_git() {
        return;
    }
    let goes_on: [&[&str]; 5] = [
        &["read-tree", "-m", "HEAD", "HEAD"],
        &["read-tree", "-m", "-u", "HEAD"],
        &["read-tree", "--reset", "-u", "other"],
        &["read-tree", "-m", "-i", "HEAD", "other"],
        &["apply", "--cached", ".git/p"],
    ];
    for args in goes_on {
        assert_eq!(both("\n", &[], args), Some(0), "{args:?}");
    }
}
