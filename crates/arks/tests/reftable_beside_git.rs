//! arks in a repository whose tables have reflogs that arks cannot list yet, or that another
//! process is joining: nothing is lost, and nothing is said to be done that is not.
//! Cite: <https://git-scm.com/docs/reftable>, <https://git-scm.com/docs/git-stash>,
//! <https://git-scm.com/docs/git-refs>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// Exit code and standard error.
fn run(dir: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-file"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code().unwrap_or(-1), said)
}

fn ok(dir: &Path, args: &[&str]) {
    let (code, said) = run(dir, args);
    assert_eq!(code, 0, "arks {args:?}: {said}");
}

fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    ok(dir.path(), &["init", "-q", "-b", "main"]);
    fs::write(dir.path().join("f"), "one\n").unwrap();
    ok(dir.path(), &["add", "f"]);
    ok(dir.path(), &["commit", "-q", "-m", "one"]);
    ok(dir.path(), &["branch", "side"]);
    dir
}

fn to_reftable(dir: &Path) {
    let args = ["refs", "migrate", "--ref-format=reftable", "--no-reflog"];
    ok(dir, &args);
}

/// Reflogs of arks are files also beside tables; expiring them locks the refs in the tables.
#[test]
fn gc_beside_reflogs_in_files() {
    let dir = repository();
    let r = dir.path();
    to_reftable(r);
    fs::write(r.join("f"), "two\n").unwrap();
    ok(r, &["commit", "-qam", "two"]);
    assert!(r.join(".git/logs/refs/heads/main").is_file());
    ok(r, &["gc", "-q"]);
    ok(r, &["gc", "-q", "--prune=now"]);
    ok(r, &["fsck"]);
    assert!(!r.join(".git/reftable/tables.list.lock").exists());
}
