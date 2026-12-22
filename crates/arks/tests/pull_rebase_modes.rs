//! `pull --rebase` and file modes: a replayed commit changes only the modes
//! that it changed itself.
//!
//! Git behaviour: git-pull(1) `--rebase`, git-rebase(1).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn out(root: &Path, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Mode Tester")
        .env("GIT_AUTHOR_EMAIL", "mode@example.com")
        .env("GIT_COMMITTER_NAME", "Mode Tester")
        .env("GIT_COMMITTER_EMAIL", "mode@example.com")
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

type Change<'a> = (Option<&'a str>, Option<u32>);

fn change(root: &Path, (text, mode): Change, subject: &str) {
    let f = root.join("f");
    if let Some(text) = text {
        fs::write(&f, text).unwrap();
    }
    if let Some(mode) = mode {
        fs::set_permissions(&f, fs::Permissions::from_mode(mode)).unwrap();
    }
    out(root, &["add", "f"]);
    out(root, &["commit", "-qm", subject]);
}

/// `f` with `mode` is committed; `up` changes it, `main` changes it too.
fn pulled(mode: u32, up: Change, local: Change) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    change(&root, (Some("one\n"), Some(mode)), "one");
    out(&root, &["switch", "-q", "-c", "up"]);
    change(&root, up, "upstream");
    out(&root, &["switch", "-q", "main"]);
    change(&root, local, "local");
    out(&root, &["pull", "--rebase", ".", "up"]);
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
    (dir, root)
}

fn mode_and_text(root: &Path) -> (String, String) {
    let entry = out(root, &["ls-tree", "HEAD", "f"]);
    (entry[..6].to_owned(), out(root, &["show", "HEAD:f"]))
}

#[test]
fn a_content_change_keeps_the_mode_of_upstream() {
    for (from, to, want) in [(0o644, 0o755, "100755"), (0o755, 0o644, "100644")] {
        let (_dir, root) = pulled(from, (None, Some(to)), (Some("two\n"), None));
        assert_eq!(mode_and_text(&root), (want.into(), "two\n".into()));
        let mode = fs::metadata(root.join("f")).unwrap().permissions().mode();
        assert_eq!(mode & 0o111 != 0, to & 0o111 != 0);
    }
}

#[test]
fn a_mode_change_keeps_the_content_of_upstream() {
    let (_dir, root) = pulled(0o644, (Some("two\n"), None), (None, Some(0o755)));
    assert_eq!(mode_and_text(&root), ("100755".into(), "two\n".into()));
    assert_eq!(
        out(&root, &["log", "--format=%s"]),
        "local\nupstream\none\n"
    );
}

#[test]
fn a_commit_that_changes_both_keeps_both() {
    let (_dir, root) = pulled(0o644, (None, Some(0o755)), (Some("two\n"), Some(0o755)));
    assert_eq!(mode_and_text(&root), ("100755".into(), "two\n".into()));
}

#[test]
fn a_mode_change_that_upstream_has_is_dropped() {
    let (_dir, root) = pulled(0o644, (None, Some(0o755)), (None, Some(0o755)));
    assert_eq!(mode_and_text(&root), ("100755".into(), "one\n".into()));
    assert_eq!(out(&root, &["log", "--format=%s"]), "upstream\none\n");
}

/// Upstream removed or renamed the file: the pull stops and the branch and
/// the file stay as they were.
#[test]
fn a_mode_change_without_its_file_is_not_dropped() {
    for upstream in ["deleted", "renamed", "renamed, and the mode changed"] {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("r");
        fs::create_dir_all(&root).unwrap();
        out(&root, &["init", "-q", "-b", "main"]);
        fs::write(root.join("k"), "k\n").unwrap();
        out(&root, &["add", "k"]);
        change(&root, (Some("one\n"), Some(0o644)), "one");
        out(&root, &["switch", "-q", "-c", "up"]);
        if upstream == "deleted" {
            out(&root, &["rm", "-q", "f"]);
        } else {
            out(&root, &["mv", "f", "f2"]);
        }
        if upstream.ends_with("changed") {
            fs::set_permissions(root.join("f2"), fs::Permissions::from_mode(0o755)).unwrap();
            out(&root, &["add", "f2"]);
        }
        out(&root, &["commit", "-qm", "upstream"]);
        out(&root, &["switch", "-q", "main"]);
        change(&root, (None, Some(0o755)), "local");
        let head = out(&root, &["rev-parse", "main"]);
        let pull = Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(["pull", "--rebase", ".", "up"])
            .current_dir(&root)
            .env("ARKS_PERSONALITY", "git")
            .env("GIT_COMMITTER_NAME", "Mode Tester")
            .env("GIT_COMMITTER_EMAIL", "mode@example.com")
            .output()
            .unwrap();
        assert_eq!(pull.status.code(), Some(1), "{upstream}");
        assert_eq!(out(&root, &["rev-parse", "main"]), head, "{upstream}");
        assert_eq!(out(&root, &["branch", "--show-current"]), "main\n");
        assert_eq!(out(&root, &["status", "--porcelain"]), "", "{upstream}");
        assert_eq!(mode_and_text(&root), ("100755".into(), "one\n".into()));
    }
}
