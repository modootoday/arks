//! End-to-end CLI tests for two items of #1017: a commit that fails after
//! `-a` or paths staged content leaves the index as it was, and
//! `GIT_CEILING_DIRECTORIES` bounds repository discovery.
//!
//! Git behaviour: git-commit(1) (`-a` and paths stage into a temporary index
//! that is dropped when the commit fails) and git(1)
//! `GIT_CEILING_DIRECTORIES`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_env(cwd: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    c.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Commit Tester")
        .env("GIT_AUTHOR_EMAIL", "commit@example.com")
        .env("GIT_COMMITTER_NAME", "Commit Tester")
        .env("GIT_COMMITTER_EMAIL", "commit@example.com")
        .env("ARKS_PERSONALITY", "git");
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().expect("spawn arks")
}

fn arks(cwd: &Path, args: &[&str]) -> Output {
    arks_env(cwd, args, &[])
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), "1\n").unwrap();
    fs::write(root.join("b"), "1\n").unwrap();
    fs::write(root.join("d/t.txt"), "hello\n").unwrap();
    out(&root, &["add", "a", "b", "d/t.txt"]);
    out(&root, &["commit", "-m", "init"]);
    (dir, root)
}

fn rejecting_hook(root: &Path, name: &str) {
    let path = root.join(".git/hooks").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn status(root: &Path) -> String {
    out(root, &["status", "--porcelain"])
}

#[test]
fn a_rejected_commit_a_leaves_the_files_unstaged() {
    for hook in ["pre-commit", "commit-msg"] {
        let (_dir, root) = repo();
        rejecting_hook(&root, hook);
        fs::write(root.join("a"), "2\n").unwrap();
        fs::write(root.join("b"), "2\n").unwrap();
        // `b` was staged by hand before the commit and stays staged.
        out(&root, &["add", "b"]);
        let commit = arks(&root, &["commit", "-qam", "rejected"]);
        assert!(!commit.status.success(), "{hook} should reject");
        assert_eq!(status(&root), " M a\nM  b\n", "after rejecting {hook}");
        assert_eq!(out(&root, &["log", "-1", "--format=%s"]).trim(), "init");
    }
}

#[test]
fn a_rejected_commit_of_named_paths_leaves_them_unstaged() {
    let (_dir, root) = repo();
    rejecting_hook(&root, "pre-commit");
    fs::write(root.join("a"), "2\n").unwrap();
    fs::write(root.join("b"), "2\n").unwrap();
    assert!(
        !arks(&root, &["commit", "-qm", "rejected", "a"])
            .status
            .success()
    );
    assert_eq!(status(&root), " M a\n M b\n");
}

#[test]
fn a_successful_commit_a_is_unaffected() {
    let (_dir, root) = repo();
    fs::write(root.join("a"), "2\n").unwrap();
    out(&root, &["commit", "-qam", "ok"]);
    assert_eq!(status(&root), "");
    assert_eq!(out(&root, &["log", "-1", "--format=%s"]).trim(), "ok");

    // With `--no-verify` the rejecting hook does not run.
    rejecting_hook(&root, "pre-commit");
    fs::write(root.join("a"), "3\n").unwrap();
    out(&root, &["commit", "-qanm", "skipped hook"]);
    assert_eq!(status(&root), "");
}

#[test]
fn ceiling_directories_bound_discovery() {
    let (dir, root) = repo();
    let sub = root.join("d");
    let found = |cwd: &Path, ceiling: &Path| {
        arks_env(
            cwd,
            &["rev-parse", "--git-dir"],
            &[("GIT_CEILING_DIRECTORIES", ceiling)],
        )
        .status
        .success()
    };
    // The top of the work tree is a ceiling: not reachable from below it.
    assert!(!found(&sub, &root));
    // The starting directory itself is always examined.
    assert!(found(&root, &root));
    assert!(found(&sub, &sub));
    // A ceiling above the repository does not hide it.
    assert!(found(&sub, dir.path()));
    // Without the variable the repository is found from the subdirectory.
    assert!(arks(&sub, &["rev-parse", "--git-dir"]).status.success());
}
