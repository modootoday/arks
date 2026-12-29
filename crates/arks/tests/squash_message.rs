//! The list of commits that `merge --squash` and `pull --squash` leave for the next commit,
//! compared with git.
//!
//! Cite: git-merge(1), `--squash`, <https://git-scm.com/docs/git-merge>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// All commits have one date, so that their order is that of the walk.
fn run(program: &str, dir: &Path, args: &[&str]) -> String {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn commit(dir: &Path, name: &str, message: &str) {
    fs::write(dir.join(name), message).unwrap();
    run("git", dir, &["add", name]);
    run("git", dir, &["commit", "-qm", message]);
}

/// `one` has a merge commit and a message of two parts, `two` one commit; `main` is below both.
fn repository() -> TempDir {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    run("git", dir, &["init", "-q", "-b", "main"]);
    commit(dir, "f", "first");
    run("git", dir, &["checkout", "-qb", "one"]);
    commit(dir, "a", "a\n\nbody\n\n\n  more");
    run("git", dir, &["checkout", "-qb", "side", "main"]);
    commit(dir, "s", "s");
    run("git", dir, &["checkout", "-q", "one"]);
    run(
        "git",
        dir,
        &["merge", "-q", "--no-ff", "-m", "joined", "side"],
    );
    commit(dir, "b", "b");
    run("git", dir, &["checkout", "-qb", "two", "main"]);
    commit(dir, "t", "t");
    commit(dir, "u", "u");
    run("git", dir, &["checkout", "-q", "main"]);
    outer
}

/// What `program` leaves; `own` puts a commit on `main` first.
fn left(program: &str, own: bool, args: &[&str]) -> String {
    let outer = repository();
    if own {
        commit(outer.path(), "w", "w");
    }
    run(program, outer.path(), args);
    fs::read_to_string(outer.path().join(".git/SQUASH_MSG")).unwrap()
}

#[test]
fn the_list_is_that_of_git() {
    let merge = ["merge", "--squash", "one"];
    let pull = ["pull", "-q", "--no-rebase", "--squash", ".", "one"];
    let several = ["merge", "--squash", "one", "two"];
    for (own, args, commits) in [
        (false, &merge[..], 4),
        (true, &merge, 4),
        (false, &pull, 4),
        (true, &pull, 4),
        (true, &several, 6),
    ] {
        let git = left("git", own, args);
        assert_eq!(git.matches("\ncommit ").count(), commits, "{args:?}");
        assert_eq!(left(env!("CARGO_BIN_EXE_arks"), own, args), git, "{args:?}");
    }
}
