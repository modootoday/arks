//! End-to-end CLI tests: `arks bookmark move` refuses to move the branch the
//! current worktree has checked out (#996).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` (`arks bookmark move` row).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Bookmark Tester")
        .env("GIT_AUTHOR_EMAIL", "bookmark@example.com")
        .env("GIT_COMMITTER_NAME", "Bookmark Tester")
        .env("GIT_COMMITTER_EMAIL", "bookmark@example.com")
        .env("ARKS_ACTOR", "bookmark-tester")
        .env("ARKS_PERSONALITY", personality)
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

fn rev(root: &Path, name: &str) -> String {
    ok(&run_arks(root, &["rev-parse", name], "git"), "rev-parse")
        .trim()
        .to_string()
}

/// Two commits on `main`, Kinetic enabled.
fn repo_with_two_commits() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-c")).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"], "git"), "init");
    fs::write(root.join("pkg-c/z"), "c\n").unwrap();
    ok(&run_arks(&root, &["add", "pkg-c/z"], "git"), "add");
    ok(&run_arks(&root, &["commit", "-m", "init"], "git"), "commit");
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    fs::write(root.join("pkg-c/z"), "c\nh\n").unwrap();
    ok(&run_arks(&root, &["add", "pkg-c/z"], "git"), "add");
    ok(
        &run_arks(&root, &["commit", "-m", "human: one"], "git"),
        "commit",
    );
    (dir, root)
}

#[test]
fn move_refuses_the_branch_checked_out_in_this_worktree() {
    let (_dir, root) = repo_with_two_commits();
    let tip = rev(&root, "refs/heads/main");

    let out = run_arks(
        &root,
        &[
            "bookmark",
            "move",
            "main",
            "--to",
            "HEAD~1",
            "--allow-backwards",
        ],
        "arks",
    );
    assert!(!out.status.success(), "the move must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot move bookmark `main`")
            && stderr.contains("checked out in this worktree")
            && stderr.contains("arks reset"),
        "{stderr}"
    );
    assert_eq!(rev(&root, "refs/heads/main"), tip, "main did not move");
    assert_eq!(
        ok(
            &run_arks(&root, &["status", "--porcelain"], "git"),
            "status"
        )
        .trim(),
        "",
        "nothing shows up as staged"
    );
}

#[test]
fn move_of_another_branch_and_a_no_op_move_still_work() {
    let (_dir, root) = repo_with_two_commits();
    let older = rev(&root, "HEAD~1");

    ok(
        &run_arks(&root, &["bookmark", "create", "bk"], "arks"),
        "bookmark create",
    );
    ok(
        &run_arks(
            &root,
            &[
                "bookmark",
                "move",
                "bk",
                "--to",
                "HEAD~1",
                "--allow-backwards",
            ],
            "arks",
        ),
        "move a bookmark that is not checked out",
    );
    assert_eq!(rev(&root, "refs/heads/bk"), older);

    // The checked-out branch already is at the working copy: nothing to move.
    ok(
        &run_arks(&root, &["bookmark", "move", "main"], "arks"),
        "move the checked-out bookmark to where it is",
    );
}
