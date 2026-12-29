//! The commands of Kinetic mode change the repository's `config` under the lock that git takes:
//! with the lock of another process they write nothing and say so, and no change of two
//! commands at the same time is lost.
//!
//! Spec: `.spec/sot/crate-architecture.sot.md` (row `arks-config`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("../global"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("ARKS_ACTOR", "tester")
        .env("ARKS_PERSONALITY", "arks")
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str]) {
    let out = arks(root, args);
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {why}");
}

fn config(root: &Path) -> String {
    fs::read_to_string(root.join(".git/config")).unwrap()
}

/// A repository with one commit, the remote `origin` and the branches `b0` to `b3`.
fn repo() -> (TempDir, PathBuf) {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("ws");
    fs::create_dir(&root).unwrap();
    fs::write(temp.path().join("global"), "").unwrap();
    ok(&root, &["init", "-b", "main"]);
    ok(&root, &["commit", "--allow-empty", "-m", "one"]);
    ok(&root, &["remote", "add", "origin", "../o.git"]);
    for i in 0..4 {
        ok(&root, &["branch", &format!("b{i}")]);
    }
    (temp, root)
}

#[test]
fn enable_with_the_lock_of_another_process_writes_no_setting_and_says_so() {
    let (_temp, root) = repo();
    let before = config(&root);
    let lock = root.join(".git/config.lock");
    fs::write(&lock, "").unwrap();
    let out = arks(&root, &["kinetic", "enable"]);
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(why.contains("could not lock config file"), "{why}");
    assert_eq!(config(&root), before);
    assert!(lock.exists());
}

#[test]
fn a_bookmark_with_the_lock_of_another_process_stays_as_it_is() {
    let (_temp, root) = repo();
    ok(&root, &["kinetic", "enable"]);
    ok(&root, &["bookmark", "track", "b0@origin"]);
    let before = config(&root);
    assert!(before.contains("[branch \"b0\"]"), "{before}");
    let lock = root.join(".git/config.lock");
    fs::write(&lock, "").unwrap();
    for args in [
        &["bookmark", "track", "b1@origin"][..],
        &["bookmark", "untrack", "b0"],
        &["bookmark", "rename", "b0", "c0"],
        &["bookmark", "delete", "b0"],
    ] {
        let out = arks(&root, args);
        let why = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}");
        assert!(why.contains("nothing was written"), "{args:?}: {why}");
        assert_eq!(config(&root), before, "{args:?}");
        ok(&root, &["rev-parse", "--verify", "refs/heads/b0"]);
        assert!(lock.exists());
    }
    fs::remove_file(&lock).unwrap();
    ok(&root, &["bookmark", "rename", "b0", "c0"]);
    let after = config(&root);
    assert!(after.contains("[branch \"c0\"]"), "{after}");
    assert!(!after.contains("[branch \"b0\"]"), "{after}");
}

/// Every command runs again until it has ended with 0.
#[test]
fn bookmarks_and_config_at_the_same_time_lose_no_change() {
    let (_temp, root) = repo();
    ok(&root, &["kinetic", "enable"]);
    std::thread::scope(|scope| {
        for i in 0..4 {
            let bookmark = format!("b{i}@origin");
            let key = format!("probe.k{i}");
            for args in [
                vec!["bookmark".to_string(), "track".into(), bookmark],
                vec!["config".to_string(), key, i.to_string()],
            ] {
                let root = &root;
                scope.spawn(move || {
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    loop {
                        let out = arks(root, &args);
                        if out.status.success() {
                            break;
                        }
                        let why = String::from_utf8_lossy(&out.stderr);
                        // Windows refuses access to a file that is about to go: to the lock
                        // that the other command just gives back, or to the file that it
                        // replaces. The words have no "lock" in them then.
                        let going = cfg!(windows) && why.contains("(os error 5)");
                        assert!(why.contains("lock") || going, "{args:?}: {why}");
                    }
                });
            }
        }
    });
    let config = config(&root);
    for i in 0..4 {
        for line in [
            format!("[branch \"b{i}\"]"),
            format!("\tmerge = refs/heads/b{i}"),
            format!("\tk{i} = {i}"),
        ] {
            let count = config.lines().filter(|l| **l == line).count();
            assert_eq!(count, 1, "{line:?} in\n{config}");
        }
    }
}
