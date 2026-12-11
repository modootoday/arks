//! End-to-end CLI tests for the rest of #1003: the `merge -m` message of a
//! stopped merge, `restore --merge` / `checkout --merge` on unmerged paths,
//! and modify/delete conflicts (file left in the tree, gone after an abort).
//!
//! Git behaviour: git-merge(1) <https://git-scm.com/docs/git-merge>,
//! git-restore(1) <https://git-scm.com/docs/git-restore> (`--merge`,
//! `--conflict=<style>`), git-checkout(1) <https://git-scm.com/docs/git-checkout>.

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

fn lines(n: u32) -> String {
    (1..=n).map(|i| format!("{i}\n")).collect()
}

fn with_line3(text: &str) -> String {
    lines(20).replace("\n3\n", &format!("\n{text}\n"))
}

/// `main` and `side` both change line 3 of `a` and both add `both`; `side`
/// deletes `del`, `main` edits it.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    fs::write(root.join("a"), lines(20)).unwrap();
    fs::write(root.join("keep"), lines(20)).unwrap();
    fs::write(root.join("del"), "d\n").unwrap();
    out(&root, &["add", "a", "keep", "del"]);
    out(&root, &["commit", "-qm", "init"]);
    out(&root, &["switch", "-q", "-c", "side"]);
    fs::write(root.join("a"), with_line3("side-3")).unwrap();
    fs::write(root.join("both"), "s\n").unwrap();
    out(&root, &["rm", "-q", "del"]);
    out(&root, &["add", "a", "both"]);
    out(&root, &["commit", "-qm", "side"]);
    out(&root, &["switch", "-q", "main"]);
    fs::write(root.join("a"), with_line3("main-3")).unwrap();
    fs::write(root.join("both"), "o\n").unwrap();
    fs::write(root.join("del"), "d\ndd\n").unwrap();
    out(&root, &["add", "a", "both", "del"]);
    out(&root, &["commit", "-qm", "main"]);
    (dir, root)
}

fn conflicted(with_base: bool) -> String {
    let base = if with_base { "||||||| base\n3\n" } else { "" };
    with_line3(&format!(
        "<<<<<<< ours\nmain-3\n{base}=======\nside-3\n>>>>>>> theirs"
    ))
}

#[test]
fn a_stopped_merge_keeps_the_message_given_with_m() {
    let (_dir, root) = repo();
    let o = arks(&root, &["merge", "side", "-m", "my message"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(root.join(".git/MERGE_MSG")).unwrap(),
        "my message\n\n# Conflicts:\n#\ta\n#\tboth\n#\tdel\n"
    );
    fs::write(root.join("a"), lines(20)).unwrap();
    fs::write(root.join("both"), "r\n").unwrap();
    out(&root, &["add", "a", "both"]);
    out(&root, &["rm", "-q", "del"]);
    out(&root, &["merge", "--continue"]);
    assert_eq!(
        out(&root, &["log", "-1", "--format=%s|%b"]).trim(),
        "my message|"
    );
    assert_eq!(
        out(&root, &["log", "-1", "--format=%p"])
            .split_whitespace()
            .count(),
        2
    );
}

#[test]
fn restore_and_checkout_merge_recreate_the_conflict() {
    let (_dir, root) = repo();
    assert_eq!(arks(&root, &["merge", "side"]).status.code(), Some(1));
    let a = || fs::read_to_string(root.join("a")).unwrap();
    let resolve = || fs::write(root.join("a"), lines(20)).unwrap();

    resolve();
    out(&root, &["restore", "--merge", "a"]);
    assert_eq!(a(), conflicted(false));

    resolve();
    out(&root, &["restore", "--conflict=diff3", "a"]);
    assert_eq!(a(), conflicted(true));

    // `merge.conflictStyle` decides for a bare `--merge`.
    resolve();
    out(&root, &["config", "merge.conflictStyle", "diff3"]);
    out(&root, &["restore", "-m", "a"]);
    assert_eq!(a(), conflicted(true));
    out(&root, &["config", "--unset", "merge.conflictStyle"]);

    resolve();
    out(&root, &["checkout", "-m", "--", "a"]);
    assert_eq!(a(), conflicted(false));

    // Without `--`, checkout says how many it recreated.
    resolve();
    fs::write(root.join("both"), "r\n").unwrap();
    let o = arks(&root, &["checkout", "--merge", "a", "both"]);
    assert!(o.status.success());
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        "Recreated 2 merge conflicts\n"
    );
    assert_eq!(a(), conflicted(false));
    // Added on both sides: an empty base.
    assert_eq!(
        fs::read_to_string(root.join("both")).unwrap(),
        "<<<<<<< ours\no\n=======\ns\n>>>>>>> theirs\n"
    );

    // The index still has the path unmerged.
    assert!(out(&root, &["status", "--porcelain"]).contains("UU a\n"));

    // A path without both sides cannot be merged, and then nothing is written.
    resolve();
    let o = arks(&root, &["restore", "--merge", "."]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        "error: path 'del' does not have all necessary versions\n"
    );
    assert_eq!(a(), lines(20));
}

#[test]
fn modify_delete_leaves_the_surviving_version_in_the_tree() {
    let (_dir, root) = repo();
    // Deleted by them: our version stays, without markers.
    let o = arks(&root, &["merge", "side"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&o.stdout).contains(
            "CONFLICT (modify/delete): del deleted in side and modified in HEAD.  \
             Version HEAD of del left in tree.\n"
        ),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    assert_eq!(fs::read_to_string(root.join("del")).unwrap(), "d\ndd\n");
    out(&root, &["merge", "--abort"]);
    assert_eq!(out(&root, &["status", "--porcelain"]), "");

    // Deleted by us: their version is left, and an abort takes it away again.
    out(&root, &["switch", "-q", "side"]);
    let o = arks(&root, &["merge", "main"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&o.stdout).contains(
            "CONFLICT (modify/delete): del deleted in HEAD and modified in main.  \
             Version main of del left in tree.\n"
        ),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    assert_eq!(fs::read_to_string(root.join("del")).unwrap(), "d\ndd\n");
    assert!(out(&root, &["status", "--porcelain"]).contains("DU del\n"));
    out(&root, &["merge", "--abort"]);
    assert!(!root.join("del").exists());
    assert_eq!(out(&root, &["status", "--porcelain"]), "");

    // `reset --merge` ends the merge the same way.
    assert_eq!(arks(&root, &["merge", "main"]).status.code(), Some(1));
    out(&root, &["reset", "--merge"]);
    assert!(!root.join("del").exists());
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}
