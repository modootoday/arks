//! `commit <path>` while a merge or a cherry-pick is in progress is refused:
//! the commit would leave out what the operation brought into other files.
//!
//! Git behaviour: git-commit(1) `--only`, `--include`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Merge Tester")
        .env("GIT_AUTHOR_EMAIL", "merge@example.com")
        .env("GIT_COMMITTER_NAME", "Merge Tester")
        .env("GIT_COMMITTER_EMAIL", "merge@example.com")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_INDEX_FILE")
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

/// `main` and `side` change `a` (a conflict); `side` also changes `b`. `a` is
/// resolved in the work tree after `op` stopped.
fn stopped(op: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    let write = |a: &str, b: &str| {
        fs::write(root.join("a"), a).unwrap();
        fs::write(root.join("b"), b).unwrap();
        out(&root, &["add", "a", "b"]);
        out(&root, &["commit", "-qm", a.trim()]);
    };
    write("base\n", "base\n");
    out(&root, &["switch", "-q", "-c", "side"]);
    write("side\n", "side\n");
    out(&root, &["switch", "-q", "main"]);
    write("main\n", "base\n");
    assert!(!arks(&root, &[op, "side"]).status.success(), "{op} stops");
    fs::write(root.join("a"), "resolved\n").unwrap();
    (dir, root)
}

#[test]
fn a_named_path_is_refused_and_nothing_changes() {
    for op in ["merge", "cherry-pick"] {
        let (_dir, root) = stopped(op);
        let head = out(&root, &["rev-parse", "HEAD"]);
        let index = fs::read(root.join(".git/index")).unwrap();
        for args in [
            &["commit", "-m", "x", "a"][..],
            &["commit", "-m", "x", "--only", "a"],
        ] {
            let o = arks(&root, args);
            assert_eq!(o.status.code(), Some(128), "{op} {args:?}");
            assert_eq!(
                String::from_utf8_lossy(&o.stderr).trim_end(),
                format!("fatal: cannot do a partial commit during a {op}.")
            );
        }
        assert_eq!(out(&root, &["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    }
}

#[test]
fn include_takes_the_whole_merge() {
    let (_dir, root) = stopped("merge");
    out(&root, &["commit", "-m", "merge", "-i", "a"]);
    assert_eq!(out(&root, &["show", "HEAD:a"]), "resolved\n");
    assert_eq!(out(&root, &["show", "HEAD:b"]), "side\n");
    // Afterwards named paths work again.
    fs::write(root.join("a"), "later\n").unwrap();
    out(&root, &["commit", "-m", "later", "a"]);
}
