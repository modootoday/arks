//! arks in a repository whose tables have reflogs that arks cannot list yet, or that another
//! process is joining: nothing is lost, and nothing is said to be done that is not.
//! Cite: <https://git-scm.com/docs/reftable>, <https://git-scm.com/docs/git-stash>,
//! <https://git-scm.com/docs/git-refs>.

use arks_oid::OidKind;
use arks_refs::reftable::ReftableStack;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// Exit code and standard error.
fn run(dir: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-file"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code().unwrap_or(-1), said)
}

fn ok(dir: &Path, args: &[&str]) {
    let (code, said) = run(dir, args);
    assert_eq!(code, 0, "arks {args:?}: {said}");
}

fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    ok(dir.path(), &["init", "-q", "-b", "main"]);
    fs::write(dir.path().join("f"), "one\n").unwrap();
    ok(dir.path(), &["add", "f"]);
    ok(dir.path(), &["commit", "-q", "-m", "one"]);
    ok(dir.path(), &["branch", "side"]);
    dir
}

fn to_reftable(dir: &Path) {
    let args = ["refs", "migrate", "--ref-format=reftable", "--no-reflog"];
    ok(dir, &args);
}

fn stack(dir: &Path) -> ReftableStack {
    ReftableStack::open(dir.join(".git/reftable"), OidKind::Sha1)
}

/// Every file of the repository with its content, but objects and what a fetch or a merge notes.
fn state(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if !path.ends_with(".git/objects") {
                    dirs.push(path);
                }
            } else if !path.ends_with(".git/FETCH_HEAD") && !path.ends_with(".git/ORIG_HEAD") {
                all.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
    }
    all.sort();
    all
}

/// A table of arks 1.3.16 with a block that is longer than its header says, with 72 refs.
#[test]
fn the_way_back_from_a_damaged_table() {
    for option in [&[][..], &["--no-reflog"]] {
        let dir = repository();
        let r = dir.path();
        to_reftable(r);
        let tables = r.join(".git/reftable");
        let table = include_bytes!("../../arks-refs/tests/reftable/blocks-too-long.ref");
        fs::write(tables.join("old.ref"), table).unwrap();
        fs::write(tables.join("tables.list"), "old.ref\n").unwrap();
        let back = ["refs", "migrate", "--ref-format=files"];
        ok(r, &[&back[..], option].concat());
        let heads = fs::read_dir(r.join(".git/refs/heads")).unwrap();
        assert_eq!(heads.count(), 71);
    }
}

/// The words and exit codes of git 2.56.1 while another process joins a table.
#[test]
fn a_locked_table_stops_no_write() {
    let dir = repository();
    let r = dir.path();
    to_reftable(r);
    let stack = stack(r);
    let table = stack.table_names().unwrap()[0].clone();
    let lock = stack.dir().join(format!("{table}.lock"));
    fs::write(&lock, "").unwrap();
    let locked = "error: unable to compact stack: data is locked\n";
    let mut told = false;
    for n in 0..4 {
        let name = format!("b{n}");
        let (code, said) = run(r, &["branch", &name]);
        assert_eq!(code, 0, "{said}");
        assert!(said.is_empty() || said == locked, "{said}");
        told |= said == locked;
        ok(r, &["rev-parse", "--verify", &name]);
    }
    assert!(told);
    assert_eq!(run(r, &["pack-refs", "--all"]), (255, locked.to_string()));
    let (code, said) = run(r, &["gc", "-q"]);
    let want = format!("{locked}error: failed to run pack-refs\n");
    assert_eq!((code, said), (0, want));
    fs::remove_file(&lock).unwrap();
    ok(r, &["pack-refs", "--all"]);
    assert_eq!(stack.table_names().unwrap().len(), 1);
}

#[test]
fn a_name_that_fits_into_no_block_is_refused_as_in_git() {
    let dir = repository();
    let r = dir.path();
    to_reftable(r);
    let before = state(r);
    let name = "x/".repeat(2100) + "x";
    let (code, said) = run(r, &["branch", &name]);
    let want = "fatal: reftable: transaction failure: entry too large\n";
    assert_eq!((code, said.as_str()), (128, want));
    assert_eq!(state(r), before);
}

/// Reflogs of arks are files also beside tables; expiring them locks the refs in the tables.
#[test]
fn gc_beside_reflogs_in_files() {
    let dir = repository();
    let r = dir.path();
    to_reftable(r);
    fs::write(r.join("f"), "two\n").unwrap();
    ok(r, &["commit", "-qam", "two"]);
    assert!(r.join(".git/logs/refs/heads/main").is_file());
    ok(r, &["gc", "-q"]);
    ok(r, &["gc", "-q", "--prune=now"]);
    ok(r, &["fsck"]);
    assert!(!r.join(".git/reftable/tables.list.lock").exists());
}
