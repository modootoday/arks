//! End-to-end CLI tests for the checkout conversion on the paths that write
//! a whole tree or single index entries (#1016): `clone`, `checkout-index`,
//! `read-tree -u` and `checkout` with paths.
//!
//! Git behaviour: gitattributes(5) <https://git-scm.com/docs/gitattributes>
//! ("eol"; attributes are taken from what is being checked out).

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

/// `w.crlf` and `d/n.crlf` are LF in the repository under `*.crlf text eol=crlf`.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    out(&root, &["config", "core.safecrlf", "false"]);
    fs::write(root.join(".gitattributes"), "*.crlf text eol=crlf\n").unwrap();
    fs::write(root.join("d/n.crlf"), "three\n").unwrap();
    fs::write(root.join("w.crlf"), "one\ntwo\n").unwrap();
    out(&root, &["add", ".gitattributes", "d/n.crlf", "w.crlf"]);
    out(&root, &["commit", "-qm", "init"]);
    (dir, root)
}

#[test]
fn clone_converts_with_the_attributes_it_checks_out() {
    let (dir, _root) = repo();
    let o = arks(
        dir.path(),
        &["clone", "-q", "-c", "core.autocrlf=false", "r", "cl"],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let cl = dir.path().join("cl");
    // The work tree had no `.gitattributes` when the files were written.
    assert_eq!(fs::read(cl.join("d/n.crlf")).unwrap(), b"three\r\n");
    assert_eq!(fs::read(cl.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");
    assert_eq!(out(&cl, &["status", "--porcelain"]), "");
}

#[test]
fn checkout_index_and_read_tree_convert() {
    let (dir, root) = repo();
    fs::remove_file(root.join("w.crlf")).unwrap();
    out(&root, &["checkout-index", "-f", "-u", "w.crlf"]);
    assert_eq!(fs::read(root.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");

    // An export elsewhere is converted as well.
    let exp = dir.path().join("exp");
    let prefix = format!("--prefix={}/", exp.to_string_lossy().replace('\\', "/"));
    out(&root, &["checkout-index", "-a", &prefix]);
    assert_eq!(fs::read(exp.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");

    // `read-tree -u` from an empty branch.
    out(&root, &["switch", "-q", "--orphan", "empty"]);
    out(&root, &["commit", "-q", "--allow-empty", "-m", "empty"]);
    assert!(!root.join("w.crlf").exists());
    out(&root, &["read-tree", "-u", "-m", "main"]);
    assert_eq!(fs::read(root.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");

    // A switch from a tree without `.gitattributes` uses the ones it checks out.
    out(&root, &["reset", "-q", "--hard"]);
    out(&root, &["switch", "-q", "main"]);
    assert_eq!(fs::read(root.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}
