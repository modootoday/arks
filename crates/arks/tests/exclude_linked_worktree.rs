//! End-to-end CLI test: `info/exclude` of the common directory applies in a
//! linked worktree (#807).
//!
//! Git behaviour: gitignore(5) (`$GIT_DIR/info/exclude`) and
//! gitrepository-layout(5) (`info` belongs to the common directory).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Fix Tester")
        .env("GIT_AUTHOR_EMAIL", "fix@example.com")
        .env("GIT_COMMITTER_NAME", "Fix Tester")
        .env("GIT_COMMITTER_EMAIL", "fix@example.com")
        .output()
        .expect("spawn arks")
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

#[test]
fn info_exclude_applies_in_a_linked_worktree() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    let wt = dir.path().join("wt");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), "1\n").unwrap();
    out(&root, &["add", "a"]);
    out(&root, &["commit", "-m", "init"]);
    out(&root, &["worktree", "add", "-b", "side", "../wt"]);
    fs::create_dir_all(root.join(".git/info")).unwrap();
    fs::write(root.join(".git/info/exclude"), "*.log\n").unwrap();

    for top in [&root, &wt] {
        fs::write(top.join("x.log"), "ignored\n").unwrap();
        fs::write(top.join("new"), "untracked\n").unwrap();
        assert_eq!(
            out(top, &["status", "--porcelain"]).trim_end(),
            "?? new",
            "{}",
            top.display()
        );
        assert_eq!(out(top, &["check-ignore", "x.log"]).trim_end(), "x.log");
    }
}
