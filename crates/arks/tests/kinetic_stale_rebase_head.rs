//! End-to-end CLI tests: a `REBASE_HEAD` left behind by a finished rebase does
//! not block Kinetic commands; a rebase state directory still does (#1020).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Fail-closed on active modal Git states).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Rebase Tester")
        .env("GIT_AUTHOR_EMAIL", "rebase@example.com")
        .env("GIT_COMMITTER_NAME", "Rebase Tester")
        .env("GIT_COMMITTER_EMAIL", "rebase@example.com")
        .env("ARKS_ACTOR", "rebase-tester")
        .env("ARKS_PERSONALITY", "arks")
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

fn repo_with_lane() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pa")).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("pa/x"), "1\n2\n3\n").unwrap();
    ok(&run_arks(&root, &["add", "pa/x"]), "add");
    ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
    ok(&run_arks(&root, &["lane", "create", "la"]), "lane create");
    ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pa", "--lane", "la", "--holder", "a", "--ttl", "600",
            ],
        ),
        "lease",
    );
    (dir, root)
}

#[test]
fn stale_rebase_head_does_not_block_lane_commit() {
    let (_dir, root) = repo_with_lane();
    let head = ok(&run_arks(&root, &["rev-parse", "HEAD"]), "rev-parse");
    // What Git leaves after a conflicted rebase has finished.
    fs::write(root.join(".git/REBASE_HEAD"), head).unwrap();

    fs::write(root.join("pa/x"), "1\n2\n3\na1\n").unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "one"]),
        "lane commit with a stale REBASE_HEAD",
    );
}

#[test]
fn rebase_state_directory_still_blocks_lane_commit() {
    let (_dir, root) = repo_with_lane();
    fs::create_dir_all(root.join(".git/rebase-merge")).unwrap();

    fs::write(root.join("pa/x"), "1\n2\n3\na1\n").unwrap();
    let out = run_arks(&root, &["lane", "commit", "la", "-m", "one"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("rebase is in progress") && stderr.contains("rebase-merge"),
        "{stderr}"
    );
}
