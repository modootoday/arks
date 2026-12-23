//! A name that is a branch and a tag: `checkout`, `switch` and `restore --source` take the
//! branch, everything else the tag, and so do these three for `<name>~0`.
//! Cite: <https://git-scm.com/docs/git-checkout> (`<commit>`),
//! <https://git-scm.com/docs/gitrevisions#_specifying_revisions>.

use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, cwd: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap()
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let out = run(ARKS, cwd, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// `both` is a branch whose commit has the file `branch`, and a tag whose commit has `tag`.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init", "-q", "-b", "main"]);
    ok(root, &["commit", "-q", "--allow-empty", "-m", "first"]);
    for (name, file) in [("both", "branch"), ("other", "tag")] {
        ok(root, &["switch", "-q", "-c", name, "main"]);
        std::fs::write(root.join(file), "x\n").unwrap();
        ok(root, &["add", file]);
        ok(root, &["commit", "-q", "-m", file]);
    }
    ok(root, &["tag", "both", "other"]);
    ok(root, &["switch", "-q", "main"]);
    dir
}

const CASES: &[(&[&str], &str)] = &[
    (&["checkout", "-q", "--detach", "both"], "branch"),
    (&["switch", "-q", "--detach", "both"], "branch"),
    (&["checkout", "-q", "both", "--", "."], "branch"),
    (&["restore", "--source", "both", "."], "branch"),
    (&["checkout", "-q", "--detach", "both~0"], "tag"),
    (&["switch", "-q", "--detach", "both^{commit}"], "tag"),
    (&["checkout", "-q", "both~0", "--", "."], "tag"),
    (&["restore", "--source=both~0", "."], "tag"),
    (&["checkout", "-q", "--detach", "tags/both"], "tag"),
    (&["reset", "-q", "--hard", "both"], "tag"),
];

fn check(program: &str) {
    for (args, file) in CASES {
        let dir = repository();
        let out = run(program, dir.path(), args);
        assert!(out.status.success(), "{program} {args:?}: {out:?}");
        for name in ["branch", "tag"] {
            let there = dir.path().join(name).exists();
            assert_eq!(there, name == *file, "{program} {args:?}: {name}");
        }
    }
}

#[test]
fn a_plain_name_is_the_branch_for_checkout_switch_and_restore() {
    check(ARKS);
}

#[test]
fn stock_git_does_the_same() {
    if Command::new("git").arg("--version").output().is_ok() {
        check("git");
    }
}
