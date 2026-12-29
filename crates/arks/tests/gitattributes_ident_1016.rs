//! End-to-end CLI tests for the attribute `ident` (#1016): the keyword is
//! written with the object name by every command that writes files, and
//! stored as `$Id$`.
//!
//! Git behaviour: gitattributes(5) <https://git-scm.com/docs/gitattributes>
//! ("ident"; attributes are taken from what is being checked out).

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

/// `id.txt` and `d/n.txt` carry `$Id$` under `*.txt ident`.
fn tree() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    out(&root, &["config", "core.safecrlf", "false"]);
    fs::write(root.join(".gitattributes"), "*.txt ident\n").unwrap();
    fs::write(root.join("id.txt"), "x $Id$ y\n").unwrap();
    fs::write(root.join("d/n.txt"), "z $Id$\n").unwrap();
    out(&root, &["add", ".gitattributes", "id.txt", "d/n.txt"]);
    out(&root, &["commit", "-qm", "init"]);
    (dir, root)
}

fn blob(root: &Path, path: &str) -> String {
    out(root, &["rev-parse", &format!("HEAD:{path}")])
        .trim()
        .to_string()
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
fn clone_expands_with_the_attributes_it_checks_out() {
    let (dir, root) = tree();
    let o = arks(
        dir.path(),
        &["clone", "-q", "-c", "core.autocrlf=false", "r", "cl"],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let cl = dir.path().join("cl");
    // The work tree had no `.gitattributes` when the files were written.
    assert_eq!(
        fs::read_to_string(cl.join("id.txt")).unwrap(),
        format!("x $Id: {} $ y\n", blob(&root, "id.txt"))
    );
    assert_eq!(
        fs::read_to_string(cl.join("d/n.txt")).unwrap(),
        format!("z $Id: {} $\n", blob(&root, "d/n.txt"))
    );
    assert_eq!(out(&cl, &["status", "--porcelain"]), "");
}

#[test]
fn checkout_index_and_read_tree_expand() {
    let (dir, root) = tree();
    let expanded = format!("x $Id: {} $ y\n", blob(&root, "id.txt"));

    fs::remove_file(root.join("id.txt")).unwrap();
    out(&root, &["checkout-index", "-f", "-u", "id.txt"]);
    assert_eq!(fs::read_to_string(root.join("id.txt")).unwrap(), expanded);

    // An export elsewhere is converted as well.
    let exp = dir.path().join("exp");
    let prefix = format!("--prefix={}/", exp.to_string_lossy().replace('\\', "/"));
    out(&root, &["checkout-index", "-a", &prefix]);
    assert_eq!(fs::read_to_string(exp.join("id.txt")).unwrap(), expanded);

    // `read-tree -u` from an empty branch.
    out(&root, &["switch", "-q", "--orphan", "empty"]);
    out(&root, &["commit", "-q", "--allow-empty", "-m", "empty"]);
    assert!(!root.join("id.txt").exists());
    out(&root, &["read-tree", "-u", "-m", "main"]);
    assert_eq!(fs::read_to_string(root.join("id.txt")).unwrap(), expanded);

    // A switch from a tree without `.gitattributes` uses the ones it checks out.
    out(&root, &["reset", "-q", "--hard"]);
    out(&root, &["switch", "-q", "main"]);
    assert_eq!(fs::read_to_string(root.join("id.txt")).unwrap(), expanded);
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}

#[test]
fn ident_expands_on_checkout_and_collapses_on_checkin() {
    let (_dir, root) = repo("*.txt ident\n", &[("id.txt", "x $Id$ y\n")]);
    let blob = out(&root, &["rev-parse", "HEAD:id.txt"]).trim().to_string();

    fs::remove_file(root.join("id.txt")).unwrap();
    out(&root, &["checkout", "--", "id.txt"]);
    let expanded = format!("x $Id: {blob} $ y\n");
    assert_eq!(fs::read_to_string(root.join("id.txt")).unwrap(), expanded);
    // The expanded keyword is not a change.
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
    assert_eq!(out(&root, &["diff"]), "");

    // An edit shows only the edit, and the stored blob keeps `$Id$`.
    fs::write(root.join("id.txt"), format!("{expanded}more\n")).unwrap();
    assert_eq!(out(&root, &["status", "--porcelain"]), " M id.txt\n");
    let diff = out(&root, &["diff"]);
    assert!(
        diff.ends_with("@@ -1 +1,2 @@\n x $Id$ y\n+more\n"),
        "{diff}"
    );
    out(&root, &["add", "id.txt"]);
    assert_eq!(
        out(&root, &["cat-file", "-p", ":id.txt"]),
        "x $Id$ y\nmore\n"
    );
    out(&root, &["commit", "-qm", "more"]);
    assert_eq!(out(&root, &["status", "--porcelain"]), "");

    // Without the attribute nothing is expanded.
    let (_dir, root) = repo("*.md ident\n", &[("id.txt", "x $Id$ y\n")]);
    fs::remove_file(root.join("id.txt")).unwrap();
    out(&root, &["checkout", "--", "id.txt"]);
    assert_eq!(
        fs::read_to_string(root.join("id.txt")).unwrap(),
        "x $Id$ y\n"
    );
}
