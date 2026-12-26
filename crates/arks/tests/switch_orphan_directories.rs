//! `switch --orphan` removes the directories that it empties, and no other (#1014).
//!
//! Git behaviour: git-switch(1) `--orphan`, all tracked files are removed
//! <https://git-scm.com/docs/git-switch>.

use std::fs;
use std::path::Path;
use std::process::Command;

fn ok(dir: &Path, args: &[&str]) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Switch Tester")
        .env("GIT_AUTHOR_EMAIL", "switch@example.com")
        .env("GIT_COMMITTER_NAME", "Switch Tester")
        .env("GIT_COMMITTER_EMAIL", "switch@example.com")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks");
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {error}");
}

#[test]
fn switch_orphan_removes_directories_it_emptied() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok(dir, &["init", "-q", "-b", "main", "."]);
    for name in ["a", "d/t", "d/deep/k", "k/tracked"] {
        let file = dir.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "text\n").unwrap();
    }
    ok(dir, &["add", "."]);
    ok(dir, &["commit", "-q", "-m", "one"]);
    fs::create_dir(dir.join("e")).unwrap();
    fs::write(dir.join("k/extra"), "x\n").unwrap();
    ok(dir, &["switch", "-q", "--orphan", "o"]);
    assert!(!dir.join("a").exists());
    assert!(!dir.join("d").exists());
    assert!(!dir.join("k/tracked").exists());
    assert!(dir.join("k/extra").is_file());
    assert!(dir.join("e").is_dir());
}

/// The directory that the command was started in stays, though it is empty.
#[test]
fn switch_orphan_keeps_the_start_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok(dir, &["init", "-q", "-b", "main", "."]);
    fs::create_dir_all(dir.join("d/e")).unwrap();
    fs::write(dir.join("d/e/x"), "text\n").unwrap();
    ok(dir, &["add", "."]);
    ok(dir, &["commit", "-q", "-m", "one"]);
    ok(&dir.join("d/e"), &["switch", "-q", "--orphan", "o"]);
    assert!(dir.join("d/e").is_dir());
    assert!(!dir.join("d/e/x").exists());
}
