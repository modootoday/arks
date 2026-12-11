//! End-to-end CLI tests for content conversion attributes and settings in
//! the classic verbs (#1016): `ident`, the index entry of a file checked out
//! with `text eol=crlf`, and `core.safecrlf`.
//!
//! Git behaviour: gitattributes(5) <https://git-scm.com/docs/gitattributes>
//! ("ident", "eol") and git-config(1) `core.safecrlf`
//! <https://git-scm.com/docs/git-config#Documentation/git-config.txt-coresafecrlf>.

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

#[test]
fn safecrlf_refuses_an_irreversible_conversion() {
    let (_dir, root) = repo("", &[]);
    out(&root, &["config", "core.safecrlf", "true"]);
    let add = |root: &Path, name: &str, bytes: &[u8]| -> (Option<i32>, String) {
        fs::write(root.join(name), bytes).unwrap();
        let o = arks(root, &["add", name]);
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stderr).trim().to_string(),
        )
    };

    out(&root, &["config", "core.autocrlf", "input"]);
    assert_eq!(
        add(&root, "mixed.txt", b"a\r\nb\n"),
        (
            Some(128),
            "fatal: CRLF would be replaced by LF in mixed.txt".to_string()
        )
    );
    assert_eq!(out(&root, &["ls-files", "mixed.txt"]), "");
    assert_eq!(
        add(&root, "crlf.txt", b"a\r\nb\r\n"),
        (
            Some(128),
            "fatal: CRLF would be replaced by LF in crlf.txt".to_string()
        )
    );
    assert_eq!(add(&root, "lf.txt", b"a\nb\n").0, Some(0));

    out(&root, &["config", "core.autocrlf", "true"]);
    assert_eq!(
        add(&root, "lf2.txt", b"a\nb\n"),
        (
            Some(128),
            "fatal: LF would be replaced by CRLF in lf2.txt".to_string()
        )
    );
    assert_eq!(add(&root, "crlf2.txt", b"a\r\nb\r\n").0, Some(0));
    // Binary content is not converted, so it is never refused.
    assert_eq!(add(&root, "bin.dat", b"a\0\r\nb\n").0, Some(0));

    // `warn` and `false` let the conversion through.
    out(&root, &["config", "core.autocrlf", "input"]);
    out(&root, &["config", "core.safecrlf", "warn"]);
    assert_eq!(add(&root, "m2.txt", b"a\r\nb\n").0, Some(0));
    out(&root, &["config", "core.safecrlf", "false"]);
    assert_eq!(add(&root, "m3.txt", b"a\r\nb\n").0, Some(0));
}
