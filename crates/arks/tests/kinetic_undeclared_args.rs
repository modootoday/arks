//! End-to-end CLI tests: Kinetic verbs reject arguments they do not declare,
//! so `--dry-run` never runs the action (#983).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Undeclared arguments).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Args Tester")
        .env("GIT_AUTHOR_EMAIL", "args@example.com")
        .env("GIT_COMMITTER_NAME", "Args Tester")
        .env("GIT_COMMITTER_EMAIL", "args@example.com")
        .env("ARKS_ACTOR", "args-tester")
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

fn refused(root: &Path, args: &[&str], arg: &str) {
    let out = run_arks(root, args);
    assert_eq!(out.status.code(), Some(2), "{args:?} must exit 2");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("unexpected argument `{arg}`")),
        "{args:?}: {stderr}"
    );
}

fn repo_with_committed_lane() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
    ok(&run_arks(&root, &["add", "pkg-a/x"]), "add");
    ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
    ok(&run_arks(&root, &["lane", "create", "la"]), "lane create");
    ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
        ),
        "lease",
    );
    fs::write(root.join("pkg-a/x"), "1\n2\n3\na1\n").unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la one"]),
        "lane commit",
    );
    (dir, root)
}

fn lane_applied(root: &Path) -> bool {
    ok(&run_arks(root, &["lane", "status", "la"]), "lane status").contains("[applied")
}

fn op_count(root: &Path) -> usize {
    ok(&run_arks(root, &["op", "log", "-n", "1000"]), "op log")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count()
}

#[test]
fn lane_apply_and_unapply_do_not_run_on_dry_run() {
    let (_dir, root) = repo_with_committed_lane();
    assert!(lane_applied(&root));

    refused(&root, &["lane", "unapply", "la", "--dry-run"], "--dry-run");
    assert!(lane_applied(&root), "the lane must still be applied");
    assert!(
        fs::read_to_string(root.join("pkg-a/x"))
            .unwrap()
            .contains("a1")
    );

    ok(&run_arks(&root, &["lane", "unapply", "la"]), "lane unapply");
    assert!(!lane_applied(&root));
    refused(&root, &["lane", "apply", "la", "--dry-run"], "--dry-run");
    assert!(!lane_applied(&root), "the lane must still be unapplied");
    refused(&root, &["lane", "apply", "la", "extra"], "extra");

    ok(
        &run_arks(&root, &["lane", "apply", "la", "--json"]),
        "lane apply",
    );
    assert!(lane_applied(&root));
}

#[test]
fn gc_journal_does_not_prune_on_dry_run() {
    let (_dir, root) = repo_with_committed_lane();
    let before = op_count(&root);
    assert!(before > 1);

    refused(
        &root,
        &["kinetic", "gc-journal", "--retain", "1", "--dry-run"],
        "--dry-run",
    );
    assert_eq!(op_count(&root), before, "the journal must be untouched");

    ok(
        &run_arks(&root, &["kinetic", "gc-journal", "--retain", "1", "--json"]),
        "gc-journal",
    );
    assert!(op_count(&root) < before);
}

#[test]
fn status_and_conflict_list_reject_unknown_flags() {
    let (_dir, root) = repo_with_committed_lane();
    refused(&root, &["kinetic", "status", "--bogus"], "--bogus");
    refused(&root, &["conflict", "list", "--bogus"], "--bogus");
    ok(&run_arks(&root, &["kinetic", "status", "--json"]), "status");
    ok(
        &run_arks(&root, &["conflict", "list", "--json"]),
        "conflict list",
    );
}
