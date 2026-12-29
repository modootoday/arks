//! End-to-end CLI tests: the classic verbs that rebuild the index or rewrite
//! the work tree keep a sparse checkout sparse (#981): `stash`, `reset`,
//! `merge`, `cherry-pick`, `revert`, `rebase`, `checkout`.
//!
//! Git behaviour: git-sparse-checkout(1)
//! <https://git-scm.com/docs/git-sparse-checkout> (paths outside the
//! patterns keep the skip-worktree bit and have no file in the work tree).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Sparse Tester")
        .env("GIT_AUTHOR_EMAIL", "sparse@example.com")
        .env("GIT_COMMITTER_NAME", "Sparse Tester")
        .env("GIT_COMMITTER_EMAIL", "sparse@example.com")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}):\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Four directories with one file each on `main`, and a cone on `d1`, `d2`.
/// Branch `other` adds a line to `d3/f.txt`, which is outside the cone.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("sp");
    for i in 1..=4 {
        fs::create_dir_all(root.join(format!("d{i}"))).unwrap();
        fs::write(root.join(format!("d{i}/f.txt")), format!("{i}\n")).unwrap();
    }
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    out(&root, &["add", "d1", "d2", "d3", "d4"]);
    out(&root, &["commit", "-qm", "init"]);
    out(&root, &["switch", "-q", "-c", "other"]);
    fs::write(root.join("d3/f.txt"), "3\no3\n").unwrap();
    out(&root, &["commit", "-qam", "other: d3"]);
    out(&root, &["switch", "-q", "main"]);
    out(&root, &["sparse-checkout", "set", "--cone", "d1", "d2"]);
    (dir, root)
}

/// `d3` and `d4` carry the skip-worktree bit, have no file, and are not
/// reported by `status`.
fn assert_sparse(root: &Path, ctx: &str) {
    let tagged = out(root, &["ls-files", "-t"]);
    let skipped: Vec<&str> = tagged.lines().filter(|l| l.starts_with("S ")).collect();
    assert_eq!(skipped, ["S d3/f.txt", "S d4/f.txt"], "{ctx}: {tagged}");
    assert!(!root.join("d3/f.txt").exists(), "{ctx}: d3 was written");
    assert!(!root.join("d4/f.txt").exists(), "{ctx}: d4 was written");
    let status = out(root, &["status", "--porcelain"]);
    assert!(
        !status.contains("d3/") && !status.contains("d4/"),
        "{ctx}: {status}"
    );
}

fn d3_at_head(root: &Path) -> String {
    out(root, &["show", "HEAD:d3/f.txt"])
}

#[test]
fn stash_keeps_the_checkout_sparse() {
    let (_dir, root) = repo();
    assert_sparse(&root, "after setup");

    fs::write(root.join("d1/f.txt"), "1\ns\n").unwrap();
    out(&root, &["stash", "-q"]);
    assert_sparse(&root, "after stash");
    // The stash records the paths outside the cone as they are in the
    // index, not as deletions.
    let tree = out(&root, &["ls-tree", "-r", "--name-only", "stash@{0}"]);
    assert_eq!(
        tree.lines().collect::<Vec<_>>(),
        ["d1/f.txt", "d2/f.txt", "d3/f.txt", "d4/f.txt"]
    );
    assert_eq!(out(&root, &["status", "--porcelain"]), "");

    out(&root, &["stash", "pop", "-q"]);
    assert_sparse(&root, "after stash pop");
    assert_eq!(out(&root, &["status", "--porcelain"]), " M d1/f.txt\n");

    out(&root, &["stash", "-q"]);
    out(&root, &["stash", "apply", "-q"]);
    assert_sparse(&root, "after stash apply");
    assert_eq!(fs::read_to_string(root.join("d1/f.txt")).unwrap(), "1\ns\n");
}

#[test]
fn reset_keeps_the_checkout_sparse() {
    let (_dir, root) = repo();
    fs::write(root.join("d1/f.txt"), "1\ns\n").unwrap();
    out(&root, &["reset", "-q", "--hard"]);
    assert_sparse(&root, "after reset --hard");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");

    // To a commit that changes a path outside the cone, and back.
    out(&root, &["reset", "-q", "--hard", "other"]);
    assert_sparse(&root, "after reset --hard other");
    assert_eq!(d3_at_head(&root), "3\no3\n");
    out(&root, &["reset", "-q", "--keep", "HEAD~1"]);
    assert_sparse(&root, "after reset --keep");
    assert_eq!(d3_at_head(&root), "3\n");
    out(&root, &["reset", "-q", "--mixed", "HEAD"]);
    assert_sparse(&root, "after reset --mixed");
}

#[test]
fn merge_and_sequencer_apply_changes_outside_the_cone() {
    let (_dir, root) = repo();
    // Fast-forward.
    out(&root, &["merge", "-q", "other"]);
    assert_sparse(&root, "after a fast-forward merge");
    assert_eq!(d3_at_head(&root), "3\no3\n");

    // Revert and cherry-pick of the same change.
    out(&root, &["revert", "--no-edit", "HEAD"]);
    assert_sparse(&root, "after revert");
    assert_eq!(d3_at_head(&root), "3\n");
    out(&root, &["cherry-pick", "other"]);
    assert_sparse(&root, "after cherry-pick");
    assert_eq!(d3_at_head(&root), "3\no3\n");

    // A true merge and a rebase with a local commit inside the cone.
    out(&root, &["reset", "-q", "--hard", "HEAD~2"]);
    out(&root, &["reset", "-q", "--hard", "HEAD~1"]);
    assert_eq!(d3_at_head(&root), "3\n");
    fs::write(root.join("d1/f.txt"), "1\ny\n").unwrap();
    out(&root, &["commit", "-qam", "main: d1"]);
    out(&root, &["branch", "before"]);
    out(&root, &["merge", "-q", "other", "-m", "merge other"]);
    assert_sparse(&root, "after a true merge");
    assert_eq!(d3_at_head(&root), "3\no3\n");
    out(&root, &["reset", "-q", "--hard", "before"]);
    out(&root, &["rebase", "-q", "other"]);
    assert_sparse(&root, "after rebase");
    assert_eq!(d3_at_head(&root), "3\no3\n");
    assert_eq!(fs::read_to_string(root.join("d1/f.txt")).unwrap(), "1\ny\n");
}

#[test]
fn checkout_moves_between_commits_that_differ_outside_the_cone() {
    let (_dir, root) = repo();
    out(&root, &["checkout", "-q", "other"]);
    assert_sparse(&root, "on other");
    assert_eq!(d3_at_head(&root), "3\no3\n");
    out(&root, &["switch", "-q", "main"]);
    assert_sparse(&root, "back on main");
    assert_eq!(d3_at_head(&root), "3\n");
}

#[test]
fn a_conflict_inside_the_cone_leaves_the_rest_sparse() {
    let (_dir, root) = repo();
    // `side` differs from `main` only inside the cone.
    out(&root, &["switch", "-q", "-c", "side"]);
    fs::write(root.join("d1/f.txt"), "x\n").unwrap();
    out(&root, &["commit", "-qam", "side: d1"]);
    out(&root, &["switch", "-q", "main"]);
    fs::write(root.join("d1/f.txt"), "y\n").unwrap();
    out(&root, &["commit", "-qam", "main: d1"]);

    assert_eq!(arks(&root, &["merge", "side"]).status.code(), Some(1));
    assert_sparse(&root, "during the conflict");
    assert!(out(&root, &["status", "--porcelain"]).contains("UU d1/f.txt\n"));
    out(&root, &["merge", "--abort"]);
    assert_sparse(&root, "after merge --abort");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}
