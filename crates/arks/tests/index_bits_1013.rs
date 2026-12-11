//! Paths with the skip-worktree or assume-unchanged bit are left to the user,
//! as in Git: status, diff, add, commit -a, stash and reset leave the local
//! edit and the bit alone (#1013). Measured against Git 2.55.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Bits Tester")
        .env("GIT_AUTHOR_EMAIL", "bits@example.com")
        .env("GIT_COMMITTER_NAME", "Bits Tester")
        .env("GIT_COMMITTER_EMAIL", "bits@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_EDITOR", "true")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("spawn arks")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(root, args);
    assert!(
        out.status.success(),
        "{args:?} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).replace('\r', "")
}

fn numbered(seventh: &str) -> String {
    (1..=20)
        .map(|i| {
            if i == 7 {
                format!("{seventh}\n")
            } else {
                format!("{i}\n")
            }
        })
        .collect()
}

/// A repository with `a` and `b` committed, a local edit of line 7 of `a`,
/// and `bit` (`--skip-worktree` or `--assume-unchanged`) set on `a`.
fn repo(bit: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    ok(&root, &["init", "-q", "-b", "main"]);
    ok(&root, &["config", "core.autocrlf", "false"]);
    fs::write(root.join("a"), numbered("7")).unwrap();
    fs::write(root.join("b"), "b\n").unwrap();
    ok(&root, &["add", "a", "b"]);
    ok(&root, &["commit", "-q", "-m", "init"]);
    fs::write(root.join("a"), numbered("local-7")).unwrap();
    ok(&root, &["update-index", bit, "a"]);
    (dir, root)
}

fn flags(root: &Path) -> String {
    ok(root, &["ls-files", "-v", "a"]).trim().to_string()
}

fn a(root: &Path) -> String {
    fs::read_to_string(root.join("a"))
        .unwrap()
        .replace('\r', "")
}

fn subject(root: &Path) -> String {
    ok(root, &["log", "-1", "--format=%s"]).trim().to_string()
}

#[test]
fn assume_unchanged_edit_is_not_seen_staged_or_committed() {
    let (_dir, root) = repo("--assume-unchanged");
    assert_eq!(ok(&root, &["status", "--porcelain"]), "");
    assert_eq!(ok(&root, &["diff", "--name-only"]), "");
    assert_eq!(ok(&root, &["diff", "HEAD", "--name-only"]), "");

    for args in [
        &["add", "."][..],
        &["add", "a"],
        &["add", "-u"],
        &["add", "-A"],
    ] {
        ok(&root, args);
    }
    assert_eq!(ok(&root, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(flags(&root), "h a");

    let commit = run(&root, &["commit", "-q", "-a", "-m", "x"]);
    assert_eq!(commit.status.code(), Some(1));
    assert_eq!(subject(&root), "init");

    fs::write(root.join("b"), "b2\n").unwrap();
    ok(&root, &["commit", "-q", "-a", "-m", "only b"]);
    assert_eq!(
        ok(&root, &["show", "--name-only", "--format=", "HEAD"]),
        "b\n"
    );
    assert_eq!(flags(&root), "h a");
    assert_eq!(a(&root), numbered("local-7"));
}

#[test]
fn committing_a_named_path_takes_the_edit_and_clears_the_bit() {
    let (_dir, root) = repo("--assume-unchanged");
    ok(&root, &["commit", "-q", "-m", "y", "a"]);
    assert_eq!(ok(&root, &["show", "HEAD:a"]), numbered("local-7"));
    assert_eq!(flags(&root), "H a");
}

#[test]
fn stash_leaves_bit_carrying_edits_alone() {
    for (bit, letter) in [("--skip-worktree", "S"), ("--assume-unchanged", "h")] {
        let (_dir, root) = repo(bit);
        let out = ok(&root, &["stash"]);
        assert!(out.contains("No local changes to save"), "{bit}: {out}");
        assert_eq!(ok(&root, &["stash", "list"]), "", "{bit}");
        assert_eq!(a(&root), numbered("local-7"), "{bit}");
        assert_eq!(flags(&root), format!("{letter} a"), "{bit}");
    }
}

#[test]
fn hard_reset_keeps_the_bits() {
    let (_dir, root) = repo("--skip-worktree");
    ok(&root, &["reset", "-q", "--hard"]);
    assert_eq!(a(&root), numbered("local-7"));
    assert_eq!(flags(&root), "S a");
    assert_eq!(ok(&root, &["status", "--porcelain"]), "");

    // As Git: the assume-unchanged file is rewritten, the bit stays.
    let (_dir2, root2) = repo("--assume-unchanged");
    ok(&root2, &["reset", "-q", "--hard"]);
    assert_eq!(a(&root2), numbered("7"));
    assert_eq!(flags(&root2), "h a");
}

#[test]
fn hard_reset_refuses_to_change_a_bit_carrying_path() {
    let (_dir, root) = repo("--skip-worktree");
    // A second commit changes `a`; the bit and the local edit stay on top.
    ok(&root, &["update-index", "--no-skip-worktree", "a"]);
    fs::write(root.join("a"), numbered("second")).unwrap();
    ok(&root, &["commit", "-q", "-a", "-m", "second"]);
    fs::write(root.join("a"), numbered("local-7")).unwrap();
    ok(&root, &["update-index", "--skip-worktree", "a"]);

    let out = run(&root, &["reset", "-q", "--hard", "HEAD~1"]);
    assert_eq!(out.status.code(), Some(128));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Entry 'a' not uptodate. Cannot merge."),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(subject(&root), "second");
    assert_eq!(a(&root), numbered("local-7"));
    assert_eq!(flags(&root), "S a");
}

#[test]
fn mixed_reset_keeps_the_bits() {
    for (bit, letter) in [("--skip-worktree", "S"), ("--assume-unchanged", "h")] {
        let (_dir, root) = repo(bit);
        fs::write(root.join("b"), "b2\n").unwrap();
        ok(&root, &["add", "b"]);
        ok(&root, &["reset", "-q"]);
        assert_eq!(flags(&root), format!("{letter} a"), "{bit}");
        assert_eq!(ok(&root, &["status", "--porcelain"]), " M b\n", "{bit}");
    }
}
