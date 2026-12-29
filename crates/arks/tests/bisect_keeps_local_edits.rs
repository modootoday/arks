//! End-to-end CLI tests: `arks bisect start` / `bisect reset` carry uncommitted
//! changes across their checkouts or refuse, and never discard them (#997).
//!
//! Git behaviour: git-bisect(1) checks out each candidate like `git checkout`,
//! which carries local changes and refuses when it would overwrite one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Bisect Tester")
        .env("GIT_AUTHOR_EMAIL", "bisect@example.com")
        .env("GIT_COMMITTER_NAME", "Bisect Tester")
        .env("GIT_COMMITTER_EMAIL", "bisect@example.com")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel))
        .unwrap()
        .replace("\r\n", "\n")
}

fn subject(root: &Path) -> String {
    ok(&run_arks(root, &["log", "--format=%s", "-1"]), "log")
        .trim()
        .to_string()
}

/// Five commits `c1`..`c5`; commit `c<i>` adds file `f<i>`.
fn five_commits() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    for i in 1..=5 {
        let name = format!("f{i}");
        fs::write(root.join(&name), format!("{i}\n")).unwrap();
        ok(&run_arks(&root, &["add", &name]), "add");
        ok(
            &run_arks(&root, &["commit", "-m", &format!("c{i}")]),
            "commit",
        );
    }
    (dir, root)
}

#[test]
fn bisect_start_and_reset_carry_a_local_edit() {
    let (_dir, root) = five_commits();
    fs::write(root.join("f1"), "1\nwip\n").unwrap();

    ok(
        &run_arks(&root, &["bisect", "start", "HEAD", "HEAD~4"]),
        "bisect start",
    );
    assert_eq!(subject(&root), "c3", "the first candidate is checked out");
    assert_eq!(read(&root, "f1"), "1\nwip\n", "the edit is carried over");
    assert_eq!(
        ok(&run_arks(&root, &["status", "--porcelain"]), "status").trim_end(),
        " M f1"
    );

    ok(&run_arks(&root, &["bisect", "reset"]), "bisect reset");
    assert_eq!(read(&root, "f1"), "1\nwip\n", "the edit survives the reset");
    assert_eq!(
        ok(&run_arks(&root, &["symbolic-ref", "HEAD"]), "symbolic-ref").trim(),
        "refs/heads/main"
    );
}

#[test]
fn bisect_start_refuses_when_the_checkout_would_overwrite_an_edit() {
    let (_dir, root) = five_commits();
    // `f4` does not exist at the first candidate `c3`.
    fs::write(root.join("f4"), "4\nwip\n").unwrap();

    let out = run_arks(&root, &["bisect", "start", "HEAD", "HEAD~4"]);
    assert!(!out.status.success(), "the checkout must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("would be overwritten by checkout") && stderr.contains("f4"),
        "{stderr}"
    );
    assert_eq!(subject(&root), "c5", "HEAD did not move");
    assert_eq!(read(&root, "f4"), "4\nwip\n");

    ok(&run_arks(&root, &["bisect", "reset"]), "bisect reset");
    assert_eq!(read(&root, "f4"), "4\nwip\n", "reset keeps the edit");
}

#[test]
fn bisect_reset_after_a_failed_start_keeps_a_local_edit() {
    let (_dir, root) = five_commits();
    fs::write(root.join("f1"), "1\nwip\n").unwrap();

    let out = run_arks(&root, &["bisect", "start", "HEAD", "HEAD"]);
    assert!(!out.status.success(), "good and bad are the same commit");
    ok(&run_arks(&root, &["bisect", "reset"]), "bisect reset");
    assert_eq!(read(&root, "f1"), "1\nwip\n");
    assert_eq!(subject(&root), "c5");
}

/// Marks go on with an edit that no step touches.
#[test]
fn bisect_marks_go_on_with_a_local_edit() {
    for (mark, next) in [("good", Some("c4")), ("bad", Some("c2")), ("skip", None)] {
        let (_dir, root) = five_commits();
        ok(
            &run_arks(&root, &["bisect", "start", "HEAD", "HEAD~4"]),
            "bisect start",
        );
        fs::write(root.join("f1"), "1\nwip\n").unwrap();
        ok(&run_arks(&root, &["bisect", mark]), mark);
        if let Some(next) = next {
            assert_eq!(subject(&root), next, "{mark}");
        }
        assert_eq!(read(&root, "f1"), "1\nwip\n", "{mark}");
        assert_eq!(
            ok(&run_arks(&root, &["status", "--porcelain"]), "status").trim_end(),
            " M f1"
        );
    }
}

/// A mark stops when the next checkout would overwrite the edit, and the
/// bisect goes on once the edit is out of the way.
#[test]
fn a_mark_stops_before_it_overwrites_an_edit() {
    let (_dir, root) = five_commits();
    ok(
        &run_arks(&root, &["bisect", "start", "HEAD", "HEAD~4"]),
        "bisect start",
    );
    // `f3` does not exist at the next candidate `c2`.
    fs::write(root.join("f3"), "3\nwip\n").unwrap();
    let out = run_arks(&root, &["bisect", "bad"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("would be overwritten by checkout"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(subject(&root), "c3", "HEAD did not move");
    assert_eq!(read(&root, "f3"), "3\nwip\n");

    ok(&run_arks(&root, &["checkout", "--", "f3"]), "checkout f3");
    ok(&run_arks(&root, &["bisect", "bad"]), "bisect bad");
    assert_eq!(subject(&root), "c2");
}

/// What the checkout says about a file does not depend on the name of the file.
#[cfg(unix)]
#[test]
fn a_file_with_the_words_of_an_error_is_named_as_any_other() {
    let (_dir, root) = five_commits();
    let name = "object not found: 1";
    ok(&run_arks(&root, &["mv", "f4", name]), "mv");
    ok(&run_arks(&root, &["commit", "-m", "c6"]), "commit");
    fs::write(root.join(name), "wip\n").unwrap();
    let out = run_arks(&root, &["bisect", "start", "HEAD", "HEAD~5"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    let said = format!("would be overwritten by checkout:\n\t{name}\n");
    assert!(stderr.contains(&said), "{stderr}");
    assert_eq!(read(&root, name), "wip\n");
}
