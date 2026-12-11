//! End-to-end CLI tests: lane operations keep a sparse checkout sparse (#981).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Sparse checkout).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Sparse Tester")
        .env("GIT_AUTHOR_EMAIL", "sparse@example.com")
        .env("GIT_COMMITTER_NAME", "Sparse Tester")
        .env("GIT_COMMITTER_EMAIL", "sparse@example.com")
        .env("ARKS_ACTOR", "sparse-tester")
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

/// Four directories, a cone on `d1` and `d2`, lane `la` leased on `d1`.
fn sparse_repo_with_lane() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("sp");
    for i in 1..=4 {
        fs::create_dir_all(root.join(format!("d{i}"))).unwrap();
    }
    ok(&run_arks(&root, &["init", "-b", "main"], "git"), "init");
    for i in 1..=4 {
        fs::write(root.join(format!("d{i}/f.txt")), format!("{i}\n")).unwrap();
    }
    ok(
        &run_arks(&root, &["add", "d1", "d2", "d3", "d4"], "git"),
        "add",
    );
    ok(&run_arks(&root, &["commit", "-m", "init"], "git"), "commit");
    ok(
        &run_arks(
            &root,
            &["sparse-checkout", "set", "--cone", "d1", "d2"],
            "git",
        ),
        "sparse-checkout set",
    );
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    ok(
        &run_arks(&root, &["lane", "create", "la"], "arks"),
        "lane create",
    );
    ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "d1", "--lane", "la", "--holder", "a", "--ttl", "600",
            ],
            "arks",
        ),
        "lease",
    );
    (dir, root)
}

/// Asserts the checkout is still sparse: `d3` and `d4` carry the bit and are not on disk.
fn assert_sparse(root: &Path, ctx: &str) {
    let tagged = ok(&run_arks(root, &["ls-files", "-t"], "git"), "ls-files -t");
    let skipped: Vec<&str> = tagged.lines().filter(|l| l.starts_with("S ")).collect();
    assert_eq!(skipped, ["S d3/f.txt", "S d4/f.txt"], "{ctx}: {tagged}");
    assert!(!root.join("d3/f.txt").exists(), "{ctx}: d3 was written");
    assert!(!root.join("d4/f.txt").exists(), "{ctx}: d4 was written");
    let status = ok(&run_arks(root, &["status", "--porcelain"], "git"), "status");
    assert!(
        !status.contains("d3/") && !status.contains("d4/"),
        "{ctx}: {status}"
    );
}

#[test]
fn lane_commit_unapply_and_apply_keep_the_checkout_sparse() {
    let (_dir, root) = sparse_repo_with_lane();
    assert_sparse(&root, "after setup");

    fs::write(root.join("d1/f.txt"), "1\ns\n").unwrap();
    let status = ok(
        &run_arks(&root, &["lane", "status", "--all"], "arks"),
        "lane status",
    );
    assert!(
        !status.contains("d3/f.txt") && !status.contains("d4/f.txt"),
        "paths outside the cone are not unassigned:\n{status}"
    );

    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la one"], "arks"),
        "lane commit",
    );
    assert_sparse(&root, "after lane commit");

    ok(
        &run_arks(&root, &["lane", "unapply", "la"], "arks"),
        "lane unapply",
    );
    assert_sparse(&root, "after lane unapply");
    assert_eq!(
        fs::read_to_string(root.join("d1/f.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "1\n"
    );

    ok(
        &run_arks(&root, &["lane", "apply", "la"], "arks"),
        "lane apply",
    );
    assert_sparse(&root, "after lane apply");
    assert!(
        fs::read_to_string(root.join("d1/f.txt"))
            .unwrap()
            .contains('s')
    );
}
