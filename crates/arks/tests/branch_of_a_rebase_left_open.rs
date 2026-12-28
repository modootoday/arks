//! The branch of a rebase or a bisect in another work tree: `checkout`, `switch` and
//! `worktree add` take it when stock Git does, and only then.
//! Cite: <https://git-scm.com/docs/git-worktree>, <https://git-scm.com/docs/git-checkout>,
//! `--ignore-other-worktrees`.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const STOCK_GIT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");

fn run(program: &str, dir: &Path, args: &[&str]) -> (i32, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", STOCK_GIT)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    let code = out.status.code().unwrap_or(-1);
    (code, String::from_utf8_lossy(&out.stderr).into_owned())
}

fn git(dir: &Path, args: &[&str]) {
    let (code, said) = run("git", dir, args);
    assert_eq!(code, 0, "git {args:?}: {said}");
}

/// `r` on `main` and the work tree `w` on `l`, which stands in the middle of `what`.
fn repository(what: &str) -> TempDir {
    let temp = TempDir::new().unwrap();
    let [r, w] = ["r", "w"].map(|name| temp.path().join(name));
    fs::create_dir(&r).unwrap();
    git(&r, &["init", "-q", "-b", "main"]);
    let commit = |dir: &Path, text: &str| {
        fs::write(dir.join("f"), text).unwrap();
        git(dir, &["add", "f"]);
        git(dir, &["commit", "-q", "-m", "c"]);
    };
    commit(&r, "one\n");
    git(&r, &["worktree", "add", "-q", "-b", "l", "../w"]);
    commit(&r, "two\n");
    for text in ["a\n", "b\n", "c\n", "d\n"] {
        commit(&w, text);
    }
    if what.contains("rebase") {
        assert_eq!(run("git", &w, &["rebase", "-q", "main"]).0, 1);
    } else {
        git(&w, &["bisect", "start"]);
    }
    if what.contains("bisect that moved HEAD") {
        git(&w, &["bisect", "bad"]);
        git(&w, &["bisect", "good", "HEAD~3"]);
    }
    if what.contains("left") {
        git(&w, &["checkout", "-q", "-f", "-b", "third"]);
    }
    temp
}

#[test]
fn a_branch_is_free_when_its_rebase_or_bisect_was_left() {
    for (what, free) in [
        ("rebase", false),
        ("bisect that moved HEAD", false),
        ("bisect without a commit", false),
        ("rebase, left", true),
        ("bisect that moved HEAD, left", true),
    ] {
        for args in [
            &["checkout", "l"][..],
            &["switch", "l"],
            &["worktree", "add", "../z", "l"],
        ] {
            let [arks, git] = [env!("CARGO_BIN_EXE_arks"), "git"].map(|program| {
                let temp = repository(what);
                let (code, said) = run(program, &temp.path().join("r"), args);
                assert_eq!(code == 0, free, "{program}: {what}: {args:?}: {said}");
                let used = "fatal: 'l' is already used by worktree at ";
                assert_eq!(said.contains(used), !free, "{program}: {what}: {said}");
                let head = fs::read_to_string(temp.path().join("r/.git/HEAD"));
                (code, head.unwrap())
            });
            assert_eq!(arks, git, "{what}: {args:?}");
        }
    }
}
