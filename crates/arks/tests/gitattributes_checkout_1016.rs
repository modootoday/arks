//! End-to-end CLI tests for the checkout conversion on the paths that write
//! a whole tree or single index entries (#1016): `clone`, `checkout-index`,
//! `read-tree -u`, and the `core.safecrlf` warning of `add`.
//!
//! Git behaviour: gitattributes(5) <https://git-scm.com/docs/gitattributes>
//! ("ident", "eol"; attributes are taken from what is being checked out) and
//! git-config(1) `core.safecrlf` <https://git-scm.com/docs/git-config>.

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

/// `id.txt` and `d/n.txt` carry `$Id$` under `*.txt ident`; `w.crlf` is LF
/// in the repository under `*.crlf text eol=crlf`.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    out(&root, &["config", "core.safecrlf", "false"]);
    fs::write(
        root.join(".gitattributes"),
        "*.txt ident\n*.crlf text eol=crlf\n",
    )
    .unwrap();
    fs::write(root.join("id.txt"), "x $Id$ y\n").unwrap();
    fs::write(root.join("d/n.txt"), "z $Id$\n").unwrap();
    fs::write(root.join("w.crlf"), "one\ntwo\n").unwrap();
    out(
        &root,
        &["add", ".gitattributes", "id.txt", "d/n.txt", "w.crlf"],
    );
    out(&root, &["commit", "-qm", "init"]);
    (dir, root)
}

fn blob(root: &Path, path: &str) -> String {
    out(root, &["rev-parse", &format!("HEAD:{path}")])
        .trim()
        .to_string()
}

#[test]
fn clone_converts_with_the_attributes_it_checks_out() {
    let (dir, root) = repo();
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
    assert_eq!(fs::read(cl.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");
    assert_eq!(out(&cl, &["status", "--porcelain"]), "");
}

#[test]
fn checkout_index_and_read_tree_convert() {
    let (dir, root) = repo();
    let expanded = format!("x $Id: {} $ y\n", blob(&root, "id.txt"));

    fs::remove_file(root.join("id.txt")).unwrap();
    fs::remove_file(root.join("w.crlf")).unwrap();
    out(&root, &["checkout-index", "-f", "id.txt", "w.crlf"]);
    assert_eq!(fs::read_to_string(root.join("id.txt")).unwrap(), expanded);
    assert_eq!(fs::read(root.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");

    // An export elsewhere is converted as well.
    let exp = dir.path().join("exp");
    let prefix = format!("--prefix={}/", exp.to_string_lossy().replace('\\', "/"));
    out(&root, &["checkout-index", "-a", &prefix]);
    assert_eq!(fs::read_to_string(exp.join("id.txt")).unwrap(), expanded);
    assert_eq!(fs::read(exp.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");

    // `read-tree -u` from an empty branch.
    out(&root, &["switch", "-q", "--orphan", "empty"]);
    out(&root, &["commit", "-q", "--allow-empty", "-m", "empty"]);
    assert!(!root.join("id.txt").exists());
    out(&root, &["read-tree", "-u", "-m", "main"]);
    assert_eq!(fs::read_to_string(root.join("id.txt")).unwrap(), expanded);
    assert_eq!(fs::read(root.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");

    // A switch from a tree without `.gitattributes` uses the ones it checks out.
    out(&root, &["reset", "-q", "--hard"]);
    out(&root, &["switch", "-q", "main"]);
    assert_eq!(fs::read_to_string(root.join("id.txt")).unwrap(), expanded);
    assert_eq!(fs::read(root.join("w.crlf")).unwrap(), b"one\r\ntwo\r\n");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}

#[test]
fn safecrlf_warns_by_default() {
    let (_dir, root) = repo();
    let add = |name: &str, bytes: &[u8]| -> (Option<i32>, String) {
        fs::write(root.join(name), bytes).unwrap();
        let o = arks(&root, &["add", name]);
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stderr).trim().to_string(),
        )
    };
    let warning = |name: &str, from: &str, to: &str| {
        format!(
            "warning: in the working copy of '{name}', {from} will be replaced by {to} the next time Git touches it"
        )
    };

    out(&root, &["config", "core.autocrlf", "input"]);
    // `false` is silent (the fixture sets it).
    assert_eq!(add("f.dat", b"a\r\nb\n"), (Some(0), String::new()));
    for (i, setting) in [Some("warn"), None].into_iter().enumerate() {
        match setting {
            Some(v) => out(&root, &["config", "core.safecrlf", v]),
            None => out(&root, &["config", "--unset", "core.safecrlf"]),
        };
        let name = format!("m{i}.dat");
        assert_eq!(
            add(&name, b"a\r\nb\n"),
            (Some(0), warning(&name, "CRLF", "LF")),
            "{setting:?}"
        );
        // The file is staged all the same.
        assert_eq!(out(&root, &["ls-files", &name]).trim(), name);
    }
    out(&root, &["config", "core.autocrlf", "true"]);
    assert_eq!(
        add("l.dat", b"a\nb\n"),
        (Some(0), warning("l.dat", "LF", "CRLF"))
    );
    // Reversible or binary content: nothing to say.
    assert_eq!(add("ok.dat", b"a\r\nb\r\n"), (Some(0), String::new()));
    assert_eq!(add("bin.dat", b"a\0\nb\n"), (Some(0), String::new()));
}
