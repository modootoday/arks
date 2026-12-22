//! A merge that changes the file mode changes the file in the work tree too.
//!
//! `merge`, `cherry-pick`, `revert` and `rebase` record the merged mode in the index; the
//! file has to get it as well, or `commit -a` records the old mode again.
//! <https://git-scm.com/docs/git-merge#_description>
//!
//! Each case has a fixed expectation, taken from stock git 2.43.0 (host, advisory), and
//! runs with stock git too when it is installed.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn command(tool: &str, dir: &Path) -> Command {
    let mut c = match tool {
        "arks" => Command::new(env!("CARGO_BIN_EXE_arks")),
        // arks-oracle: stock git is invoked strictly as a test oracle.
        _ => Command::new("git"),
    };
    c.current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

fn tools() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    if git.is_ok_and(|o| o.status.success()) {
        vec!["arks", "git"]
    } else {
        vec!["arks"]
    }
}

fn arks(dir: &Path, args: &[&str]) -> String {
    let out = command("arks", dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "arks {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn commit(dir: &Path, text: &str, mode: u32, message: &str) {
    let f = dir.join("f");
    fs::write(&f, text).unwrap();
    fs::set_permissions(&f, fs::Permissions::from_mode(mode)).unwrap();
    arks(dir, &["add", "f"]);
    arks(dir, &["commit", "-q", "-m", message]);
}

fn executable(dir: &Path) -> bool {
    let mode = fs::metadata(dir.join("f")).unwrap().permissions().mode();
    mode & 0o100 != 0
}

const BASE: &str = "1\n2\n3\n4\n5\n";
const SIDE: &str = "1\n2\n3\n4\n5\nside\n";
const MAIN: &str = "main\n1\n2\n3\n4\n5\n";

/// A repository on `main`; `side` changes the mode, and the content to `side`.
fn repository(from: u32, to: u32, side: &str) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    commit(r, BASE, from, "one");
    arks(r, &["checkout", "-q", "-b", "side"]);
    commit(r, side, to, "side");
    arks(r, &["checkout", "-q", "main"]);
    commit(r, MAIN, from, "main");
    tmp
}

/// The mode reached the file: nothing to commit, and `commit -a` keeps it.
fn check(r: &Path, to: u32, ctx: &str) {
    assert_eq!(executable(r), to == 0o755, "{ctx}");
    assert_eq!(arks(r, &["status", "--porcelain"]), "", "{ctx}");
    let text = fs::read_to_string(r.join("f")).unwrap();
    fs::write(r.join("f"), format!("{text}more\n")).unwrap();
    arks(r, &["commit", "-q", "-a", "-m", "next"]);
    let entry = arks(r, &["ls-tree", "HEAD", "f"]);
    assert!(entry.starts_with(&format!("100{to:o} ")), "{ctx}: {entry}");
}

const BOTH_WAYS: [(u32, u32); 2] = [(0o644, 0o755), (0o755, 0o644)];

#[test]
fn merge_cherry_pick_and_rebase_change_the_file() {
    for (from, to) in BOTH_WAYS {
        for side in [SIDE, BASE] {
            for args in [
                ["merge", "side"],
                ["cherry-pick", "side"],
                ["rebase", "main"],
            ] {
                for tool in tools() {
                    let tmp = repository(from, to, side);
                    let r = tmp.path();
                    if args[0] == "rebase" {
                        arks(r, &["checkout", "-q", "side"]);
                    }
                    let out = command(tool, r).args(args).output().unwrap();
                    let ctx = format!(
                        "{tool} {args:?}, {from:o} to {to:o}: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                    assert_eq!(out.status.code(), Some(0), "{ctx}");
                    check(r, to, &ctx);
                }
            }
        }
    }
}

#[test]
fn revert_changes_the_file_back() {
    for (from, to) in BOTH_WAYS {
        for tool in tools() {
            let tmp = TempDir::new().unwrap();
            let r = tmp.path();
            arks(r, &["init", "-q", "-b", "main"]);
            commit(r, BASE, to, "one");
            commit(r, SIDE, from, "change");
            commit(r, &format!("main\n{SIDE}"), from, "later");
            let out = command(tool, r)
                .args(["revert", "--no-edit", "HEAD~1"])
                .output()
                .unwrap();
            let ctx = format!("{tool}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(out.status.code(), Some(0), "{ctx}");
            check(r, to, &ctx);
        }
    }
}

#[test]
fn a_conflict_changes_the_file_mode_too() {
    for (from, to) in BOTH_WAYS {
        for args in [
            ["merge", "side"],
            ["cherry-pick", "side"],
            ["rebase", "main"],
        ] {
            for tool in tools() {
                let tmp = repository(from, to, "S\n2\n3\n4\n5\n");
                let r = tmp.path();
                commit(r, "M\n2\n3\n4\n5\n", from, "same line");
                if args[0] == "rebase" {
                    arks(r, &["checkout", "-q", "side"]);
                }
                let out = command(tool, r).args(args).output().unwrap();
                assert_eq!(out.status.code(), Some(1), "{tool} {args:?}");
                assert_eq!(executable(r), to == 0o755, "{tool} {args:?} {to:o}");
            }
        }
    }
}
