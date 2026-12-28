//! Commands that write the files of a commit, in a repository whose objects have SHA-256 names.
//!
//! Cite: <https://git-scm.com/docs/hash-function-transition>, and Git 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn ok(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-file"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .expect("spawn arks");
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {message}");
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

#[test]
fn files_and_index_follow_the_commit() {
    let dir = TempDir::new().unwrap();
    let r = dir.path().join("r");
    let args = ["init", "-q", "-b", "main", "--object-format=sha256", "r"];
    ok(dir.path(), &args);
    fs::create_dir(r.join("d")).unwrap();
    for text in ["1\n", "2\n"] {
        fs::write(r.join("f"), text).unwrap();
        fs::write(r.join("d/g"), text).unwrap();
        ok(&r, &["add", "f", "d"]);
        ok(&r, &["commit", "-q", "-m", text.trim()]);
    }
    let holds = |text: &str| {
        assert_eq!(fs::read_to_string(r.join("f")).unwrap(), text);
        assert_eq!(fs::read_to_string(r.join("d/g")).unwrap(), text);
        assert_eq!(ok(&r, &["status", "--short"]), "");
        assert_eq!(ok(&r, &["ls-files"]), "d/g\nf");
    };
    ok(&r, &["checkout", "-q", "--detach", "HEAD~1"]);
    holds("1\n");
    ok(&r, &["checkout", "-q", "main"]);
    holds("2\n");
    ok(&r, &["checkout", "-q", "-f", "--detach", "HEAD~1"]);
    holds("1\n");
    ok(&r, &["checkout", "-q", "-f", "main"]);
    holds("2\n");
    fs::write(r.join("f"), "3\n").unwrap();
    ok(&r, &["stash", "-q"]);
    holds("2\n");
    ok(&r, &["stash", "pop", "-q"]);
    assert_eq!(fs::read_to_string(r.join("f")).unwrap(), "3\n");
    ok(&r, &["reset", "-q", "--hard", "HEAD~1"]);
    holds("1\n");
    ok(&r, &["worktree", "add", "-q", "--detach", "../w"]);
    let w = dir.path().join("w");
    assert_eq!(fs::read_to_string(w.join("d/g")).unwrap(), "1\n");
    assert_eq!(ok(&w, &["status", "--short"]), "");
}

/// The files that a partial clone does not have yet are looked for in the trees.
#[test]
fn a_partial_clone_gets_the_files_that_it_needs() {
    let dir = TempDir::new().unwrap();
    let r = dir.path().join("r");
    let args = ["init", "-q", "-b", "main", "--object-format=sha256", "r"];
    ok(dir.path(), &args);
    ok(&r, &["config", "uploadpack.allowFilter", "true"]);
    ok(&r, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    fs::create_dir(r.join("d")).unwrap();
    let files = [("a", "1\n"), ("b", "2\n"), ("d/c", "3\n"), ("d/e", "4\n")];
    for (name, text) in files {
        fs::write(r.join(name), text).unwrap();
    }
    ok(&r, &["add", "a", "b", "d"]);
    ok(&r, &["commit", "-q", "-m", "one"]);
    let path = r.to_str().unwrap().replace('\\', "/");
    let url = format!("file:///{}", path.trim_start_matches('/'));
    ok(
        dir.path(),
        &["clone", "-q", "--filter=blob:none", &url, "c"],
    );
    let c = dir.path().join("c");
    for (name, text) in files {
        assert_eq!(fs::read_to_string(c.join(name)).unwrap(), text, "{name}");
    }
    assert_eq!(ok(&c, &["status", "--short"]), "");
    let format = ok(&c, &["config", "extensions.objectFormat"]);
    assert_eq!(format, "sha256");
}
