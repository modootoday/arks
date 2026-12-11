//! End-to-end CLI tests: stale hook index files are swept and `undo` after a
//! journal compaction says so (#980).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Leftovers).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Leftover Tester")
        .env("GIT_AUTHOR_EMAIL", "leftover@example.com")
        .env("GIT_COMMITTER_NAME", "Leftover Tester")
        .env("GIT_COMMITTER_EMAIL", "leftover@example.com")
        .env("ARKS_ACTOR", "leftover-tester")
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

/// A hook index whose owner is gone. Where the host cannot tell whether a
/// process is alive, only an old file counts, so the file is also aged.
fn plant_stale_hook_index(root: &Path) -> PathBuf {
    let path = root.join(".git/arks-hook-index-4294967294-0");
    fs::write(&path, b"stale").unwrap();
    let two_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86_400);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(two_days_ago)
        .unwrap();
    path
}

#[test]
fn gc_journal_removes_a_stale_hook_index() {
    let (_dir, root) = repo_with_committed_lane();
    let stale = plant_stale_hook_index(&root);

    ok(&run_arks(&root, &["kinetic", "gc-journal"]), "gc-journal");
    assert!(!stale.exists(), "the stale hook index must be removed");
}

#[test]
fn undo_after_compaction_says_nothing_is_left() {
    let (_dir, root) = repo_with_committed_lane();
    ok(
        &run_arks(&root, &["kinetic", "gc-journal", "--retain", "1"]),
        "gc-journal",
    );

    for args in [&["undo"][..], &["undo", "--preview"][..]] {
        let out = run_arks(&root, args);
        assert!(!out.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("nothing left to undo") && stderr.contains("gc-journal"),
            "{args:?}: {stderr}"
        );
        assert!(!stderr.contains("not found: operation"), "{stderr}");
    }
}
