//! End-to-end CLI test for the index entry of a file that `checkout` or
//! `restore` with paths writes with `text eol=crlf` (#1016).
//!
//! Git behaviour: gitattributes(5) <https://git-scm.com/docs/gitattributes>
//! ("eol").

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Attr Tester")
        .env("GIT_AUTHOR_EMAIL", "attr@example.com")
        .env("GIT_COMMITTER_NAME", "Attr Tester")
        .env("GIT_COMMITTER_EMAIL", "attr@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_EDITOR")
        .env_remove("EDITOR")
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

/// A repository with `core.autocrlf=false` and `attributes` plus `files`
/// committed.
fn repo(attributes: &str, files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    fs::write(root.join(".gitattributes"), attributes).unwrap();
    out(&root, &["add", ".gitattributes"]);
    for (name, text) in files {
        fs::write(root.join(name), text).unwrap();
        out(&root, &["add", name]);
    }
    out(&root, &["commit", "-qm", "init"]);
    (dir, root)
}

#[test]
fn path_checkout_refreshes_the_index_entry() {
    let (_dir, root) = repo("*.txt text eol=crlf\n", &[]);
    // Stored with LF while the work tree file had LF: the entry records 6 bytes.
    fs::write(root.join("t.txt"), "hello\n").unwrap();
    out(&root, &["add", "t.txt"]);
    out(&root, &["commit", "-qm", "t"]);

    let size = |root: &Path| -> String {
        out(root, &["ls-files", "--debug", "t.txt"])
            .lines()
            .find_map(|l| l.trim().strip_prefix("size: ").map(str::to_string))
            .unwrap_or_default()
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string()
    };
    for restore in [
        &["checkout", "--", "t.txt"][..],
        &["checkout", "HEAD", "--", "t.txt"][..],
        &["restore", "t.txt"][..],
    ] {
        fs::remove_file(root.join("t.txt")).unwrap();
        out(&root, restore);
        assert_eq!(
            fs::read(root.join("t.txt")).unwrap(),
            b"hello\r\n",
            "{restore:?}"
        );
        // The entry now describes the 7-byte file, so a stat comparison
        // (stock Git's `status`) sees it as unchanged.
        assert_eq!(size(&root), "7", "{restore:?}");
        assert_eq!(out(&root, &["status", "--porcelain"]), "", "{restore:?}");
    }
}
