//! `fetch` with a ref that cannot be written: the others are fetched, and with `--atomic`
//! none is.
//!
//! Cite: <https://git-scm.com/docs/git-fetch> (`--atomic`). Every row was measured with git
//! 2.43.0; the refs are the same with 2.56.1, which leaves out the reason and has 254 for 255.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "a");
        command.env(format!("GIT_{who}_EMAIL"), "a@example.com");
    }
    command
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("ARKS_PERSONALITY", "git");
    command.output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {said}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A clone whose `origin/x/y` is where the new branch `x` of the remote belongs. The branch
/// `z` comes after it and has a new commit.
fn clone_with_a_ref_in_the_way() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let up = dir.path().join("up");
    fs::create_dir(&up).unwrap();
    ok(&up, &["init", "-q", "-b", "main"]);
    ok(&up, &["commit", "-q", "--allow-empty", "-m", "one"]);
    ok(&up, &["branch", "z"]);
    ok(dir.path(), &["clone", "-q", "up", "here"]);
    let here = dir.path().join("here");
    ok(
        &here,
        &["update-ref", "refs/remotes/origin/x/y", "origin/main"],
    );
    ok(&up, &["commit", "-q", "--allow-empty", "-m", "two"]);
    ok(&up, &["branch", "-f", "z"]);
    ok(&up, &["branch", "x"]);
    ok(&up, &["tag", "t"]);
    (dir, here)
}

/// The exit code, then each ref but `HEAD` with the subject of its commit.
fn row(here: &Path, args: &[&str]) -> (String, String) {
    let out = arks(here, args);
    let format = "--format=%(refname:lstrip=2)=%(contents:subject)";
    let refs = ok(here, &["for-each-ref", format, "refs/remotes", "refs/tags"]);
    let refs = refs.lines().filter(|line| !line.contains("HEAD"));
    let code = out.status.code().unwrap();
    let refs: Vec<_> = refs.collect();
    let said = String::from_utf8(out.stderr).unwrap();
    (format!("{code} {}", refs.join(" ")), said)
}

const REASON: &str = "error: cannot lock ref 'refs/remotes/origin/x': \
                      'refs/remotes/origin/x/y' exists; cannot create 'refs/remotes/origin/x'\n";
const HINT: &str = "error: some local refs could not be updated; try running\n \
                    'git remote prune origin' to remove any old, conflicting branches\n";
const UNCHANGED: &str = "origin/main=one origin/x/y=one origin/z=one";

#[test]
fn the_other_refs_are_fetched() {
    let (_dir, here) = clone_with_a_ref_in_the_way();
    let (refs, said) = row(&here, &["fetch"]);
    assert_eq!(refs, "1 origin/main=two origin/x/y=one origin/z=two t=two");
    let line = " ! [new branch]      x          -> origin/x  (unable to update local ref)\n";
    assert!(said.contains(&format!("{REASON}{line}")), "{said}");
    assert!(said.ends_with(HINT), "{said}");
    let fetched = fs::read_to_string(here.join(".git/FETCH_HEAD")).unwrap();
    for name in ["branch 'main'", "branch 'x'", "branch 'z'", "tag 't'"] {
        assert!(fetched.contains(name), "{name}: {fetched}");
    }
}

#[test]
fn a_quiet_fetch_names_the_reason() {
    let (_dir, here) = clone_with_a_ref_in_the_way();
    let (refs, said) = row(&here, &["fetch", "-q"]);
    assert_eq!(refs, "1 origin/main=two origin/x/y=one origin/z=two t=two");
    assert_eq!(said, format!("{REASON}{HINT}"));
}

#[test]
fn an_atomic_fetch_changes_nothing() {
    let (_dir, here) = clone_with_a_ref_in_the_way();
    let (refs, said) = row(&here, &["fetch", "--atomic"]);
    assert_eq!(refs, format!("255 {UNCHANGED}"));
    assert!(said.ends_with(REASON), "{said}");
    assert_eq!(
        fs::read_to_string(here.join(".git/FETCH_HEAD")).unwrap(),
        ""
    );
    // Two refs of one fetch can also be in the way of each other.
    let specs = ["main:refs/k/a", "z:refs/k/a/b"];
    let (refs, _) = row(&here, &["fetch", "--atomic", "origin", specs[0], specs[1]]);
    assert_eq!(refs, format!("254 {UNCHANGED}"));
    assert_eq!(ok(&here, &["for-each-ref", "refs/k"]), "");
}

#[test]
fn a_pruned_ref_is_in_the_way_of_an_atomic_fetch_only() {
    let moved = "0 origin/main=two origin/x=two origin/z=two t=two";
    let kept = format!("255 {UNCHANGED}");
    for (option, expected) in [("--no-atomic", moved), ("--atomic", &kept)] {
        let (_dir, here) = clone_with_a_ref_in_the_way();
        let (refs, _) = row(&here, &["fetch", "--prune", option]);
        assert_eq!(refs, expected, "{option}");
    }
}
