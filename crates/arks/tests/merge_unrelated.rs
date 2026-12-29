//! `merge --allow-unrelated-histories` (#1625), compared with git.
//! Cite: <https://git-scm.com/docs/git-merge> (`--allow-unrelated-histories`).

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

/// The histories of `main` and `side` have no commit in common; `side` has `theirs`.
fn result(program: &str, theirs: &[(&str, &str)], args: &[&str]) -> Vec<(Option<i32>, String)> {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    let git = |args: &[&str]| run("git", dir, args);
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "core.autocrlf", "false"]);
    fs::write(dir.join("a"), "a\n").unwrap();
    git(&["add", "a"]);
    git(&["commit", "-qm", "ours"]);
    git(&["checkout", "-q", "--orphan", "side"]);
    git(&["rm", "-qrf", "."]);
    for (name, text) in theirs {
        fs::write(dir.join(name), text).unwrap();
        git(&["add", name]);
    }
    git(&["commit", "-qm", "theirs"]);
    git(&["checkout", "-q", "main"]);
    let mut all = vec![run(program, dir, args)];
    all.push(git(&["log", "--all", "--format=%H %P %T %s"]));
    all.push(git(&["ls-files", "-s"]));
    // 1.x writes another message for a pull that ends in a conflict (#1743).
    let is_pull = args[0] == "pull";
    for name in [
        "a",
        "b",
        ".git/MERGE_HEAD",
        ".git/MERGE_MSG",
        ".git/SQUASH_MSG",
    ] {
        if is_pull && name == ".git/MERGE_MSG" {
            continue;
        }
        all.push((
            None,
            format!("{:?}", fs::read_to_string(dir.join(name)).ok()),
        ));
    }
    all
}

#[test]
fn histories_without_a_common_commit_merge() {
    let other: &[(&str, &str)] = &[("b", "b\n")];
    let same: &[(&str, &str)] = &[("a", "a\n"), ("b", "b\n")];
    let conflict: &[(&str, &str)] = &[("a", "other\n"), ("b", "b\n")];
    let allow = "--allow-unrelated-histories";
    for (theirs, code) in [(other, 0), (same, 0), (conflict, 1)] {
        for args in [
            &["merge", "--no-edit", allow, "side"][..],
            &["merge", allow, "--squash", "side"],
            &["merge", allow, "--no-commit", "side"],
            &["pull", "--no-rebase", "--no-edit", allow, ".", "side"],
        ] {
            let as_git = result("git", theirs, args);
            assert_eq!(as_git[0].0, Some(code), "{args:?}");
            assert_eq!(result(ARKS, theirs, args), as_git, "{args:?} {theirs:?}");
        }
        let args = ["merge", "--no-edit", "side"];
        let as_git = result("git", theirs, &args);
        assert_eq!(as_git[0].0, Some(128));
        assert_eq!(result(ARKS, theirs, &args), as_git, "{theirs:?}");
    }
}
