//! `reset --hard` and `stash` in a repository with a submodule.
//!
//! Git behaviour: git-reset(1), git-stash(1); a submodule is left alone.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn out(root: &Path, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Sub Tester")
        .env("GIT_AUTHOR_EMAIL", "sub@example.com")
        .env("GIT_COMMITTER_NAME", "Sub Tester")
        .env("GIT_COMMITTER_EMAIL", "sub@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("spawn arks");
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// `f` and the submodule `sub` are committed, `f` has an uncommitted edit.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("sub")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    fs::write(root.join("f"), "one\n").unwrap();
    out(&root, &["add", "f"]);
    let info = format!("160000,{},sub", "1".repeat(40));
    out(&root, &["update-index", "--add", "--cacheinfo", &info]);
    out(&root, &["commit", "-qm", "init"]);
    fs::write(root.join("sub/file"), "in the submodule\n").unwrap();
    fs::write(root.join("f"), "edit\n").unwrap();
    (dir, root)
}

fn assert_submodule_untouched(root: &Path) {
    assert_eq!(
        fs::read_to_string(root.join("sub/file")).unwrap(),
        "in the submodule\n"
    );
    let entry = format!("160000 {} 0\tsub\n", "1".repeat(40));
    assert_eq!(out(root, &["ls-files", "-s", "sub"]), entry);
}

#[test]
fn reset_hard_restores_the_files_beside_a_submodule() {
    let (_dir, root) = repo();
    out(&root, &["reset", "-q", "--hard"]);
    assert_eq!(fs::read_to_string(root.join("f")).unwrap(), "one\n");
    assert_submodule_untouched(&root);
}

#[test]
fn stash_and_pop_work_beside_a_submodule() {
    let (_dir, root) = repo();
    out(&root, &["stash", "push", "-q"]);
    assert_eq!(fs::read_to_string(root.join("f")).unwrap(), "one\n");
    assert_submodule_untouched(&root);
    out(&root, &["stash", "pop", "-q"]);
    assert_eq!(fs::read_to_string(root.join("f")).unwrap(), "edit\n");
    assert_eq!(out(&root, &["stash", "list"]), "");
    assert_submodule_untouched(&root);
}
