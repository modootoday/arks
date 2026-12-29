//! End-to-end CLI tests for `core.safecrlf` in `add` (#1016).
//!
//! Git behaviour: git-config(1) `core.safecrlf`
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

/// A repository with `core.autocrlf=false` and `attributes` committed.
fn repo(attributes: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    fs::write(root.join(".gitattributes"), attributes).unwrap();
    out(&root, &["add", ".gitattributes"]);
    out(&root, &["commit", "-qm", "init"]);
    (dir, root)
}

#[test]
fn safecrlf_refuses_an_irreversible_conversion() {
    let (_dir, root) = repo("");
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

#[test]
fn safecrlf_warns_by_default() {
    let (_dir, root) = repo("");
    out(&root, &["config", "core.safecrlf", "false"]);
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

#[test]
fn renormalize_does_not_ask_safecrlf() {
    for (autocrlf, safecrlf) in [("input", "true"), ("input", "warn"), ("true", "true")] {
        let (_dir, root) = repo("");
        fs::write(root.join("f"), "a\nb\n").unwrap();
        out(&root, &["add", "f"]);
        out(&root, &["commit", "-qm", "f"]);
        fs::write(root.join("f"), "a\r\nc\n").unwrap();
        out(&root, &["config", "core.autocrlf", autocrlf]);
        out(&root, &["config", "core.safecrlf", safecrlf]);
        let added = arks(&root, &["add", "--renormalize", "."]);
        assert_eq!(added.status.code(), Some(0), "{added:?}");
        assert!(added.stderr.is_empty(), "{added:?}");
        assert_eq!(out(&root, &["cat-file", "-p", ":f"]), "a\nc\n");
    }
}
