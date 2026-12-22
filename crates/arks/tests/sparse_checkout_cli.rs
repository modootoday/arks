//! End-to-end CLI tests of the cone mode of `sparse-checkout`: which files
//! are in the work tree.
//!
//! Git behaviour: git-sparse-checkout(1)
//! <https://git-scm.com/docs/git-sparse-checkout>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn out(root: &Path, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Sparse Tester")
        .env("GIT_AUTHOR_EMAIL", "sparse@example.com")
        .env("GIT_COMMITTER_NAME", "Sparse Tester")
        .env("GIT_COMMITTER_EMAIL", "sparse@example.com")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks");
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}):\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// One commit with a file at the root and in `a/`, `a/b/`, `a/z/` and `k/`.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("sp");
    for name in ["root.txt", "a/f.txt", "a/b/f.txt", "a/z/f.txt", "k/f.txt"] {
        write(&root, name, &format!("{name}\n"));
    }
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    out(&root, &["add", "."]);
    out(&root, &["commit", "-qm", "one"]);
    (dir, root)
}

/// Cone mode takes the files directly in each parent of a cone directory,
/// and `add`, `list` and `reapply` keep to the directories that were set.
#[test]
fn cone_includes_files_beside_the_path_to_a_directory() {
    let (_dir, root) = repo();
    let files = || -> Vec<&str> {
        ["root.txt", "a/f.txt", "a/b/f.txt", "a/z/f.txt", "k/f.txt"]
            .into_iter()
            .filter(|f| root.join(f).exists())
            .collect()
    };
    out(&root, &["sparse-checkout", "set", "--cone", "a/b"]);
    assert_eq!(files(), ["root.txt", "a/f.txt", "a/b/f.txt"]);
    assert_eq!(out(&root, &["sparse-checkout", "list"]), "a/b\n");
    out(&root, &["sparse-checkout", "reapply"]);
    assert_eq!(files(), ["root.txt", "a/f.txt", "a/b/f.txt"]);
    out(&root, &["sparse-checkout", "add", "k"]);
    assert_eq!(files(), ["root.txt", "a/f.txt", "a/b/f.txt", "k/f.txt"]);
    assert_eq!(out(&root, &["sparse-checkout", "list"]), "a/b\nk\n");
    out(&root, &["sparse-checkout", "set", "a", "a/b"]);
    assert_eq!(files(), ["root.txt", "a/f.txt", "a/b/f.txt", "a/z/f.txt"]);
    assert_eq!(out(&root, &["sparse-checkout", "list"]), "a\n");
}
