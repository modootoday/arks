//! End-to-end CLI tests for concurrent `add` and `config` writers (#1015): a
//! process either takes effect or fails with a non-zero exit; an exit of 0
//! with the entry or key missing is a lost update.
//!
//! Git behaviour: the lock file is taken before the index or the config file
//! is read (<https://git-scm.com/docs/api-lockfile>).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Barrier};
use tempfile::TempDir;

const WRITERS: usize = 8;
const ROUNDS: usize = 6;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Lock Tester")
        .env("GIT_AUTHOR_EMAIL", "lock@example.com")
        .env("GIT_COMMITTER_NAME", "Lock Tester")
        .env("GIT_COMMITTER_EMAIL", "lock@example.com")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn stdout(root: &Path, args: &[&str]) -> String {
    let out = arks(root, args);
    assert!(
        out.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    stdout(&root, &["init", "-b", "main"]);
    fs::write(root.join("base"), "b\n").unwrap();
    stdout(&root, &["add", "base"]);
    stdout(&root, &["commit", "-m", "init"]);
    (dir, root)
}

/// Start `WRITERS` processes at the same moment; returns each exit status.
fn race(root: &Path, args_for: impl Fn(usize) -> Vec<String>) -> Vec<bool> {
    let barrier = Arc::new(Barrier::new(WRITERS));
    let handles: Vec<_> = (0..WRITERS)
        .map(|i| {
            let (root, args, barrier) = (root.to_path_buf(), args_for(i), Arc::clone(&barrier));
            std::thread::spawn(move || {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                barrier.wait();
                arks(&root, &args).status.success()
            })
        })
        .collect();
    handles.into_iter().map(|h| h.join().unwrap()).collect()
}

#[test]
fn concurrent_add_never_reports_success_for_a_dropped_entry() {
    for round in 0..ROUNDS {
        let (_dir, root) = repo();
        for i in 0..WRITERS {
            fs::write(root.join(format!("f{i}")), format!("{i}\n")).unwrap();
        }
        let ok = race(&root, |i| vec!["add".into(), format!("f{i}")]);
        let staged = stdout(&root, &["ls-files"]);
        for (i, ok) in ok.iter().enumerate() {
            if *ok {
                assert!(
                    staged.lines().any(|l| l == format!("f{i}")),
                    "round {round}: `add f{i}` exited 0 but f{i} is not staged:\n{staged}"
                );
            }
        }
        assert!(
            ok.iter().any(|ok| *ok),
            "round {round}: no writer succeeded"
        );
        assert!(!root.join(".git/index.lock").exists(), "stale index.lock");
        // A writer that lost the race can retry and then takes effect.
        for (i, ok) in ok.iter().enumerate() {
            if !*ok {
                stdout(&root, &["add", &format!("f{i}")]);
            }
        }
        assert_eq!(stdout(&root, &["ls-files"]).lines().count(), WRITERS + 1);
    }
}

#[test]
fn concurrent_config_never_reports_success_for_a_dropped_key() {
    for round in 0..ROUNDS {
        let (_dir, root) = repo();
        let ok = race(&root, |i| {
            vec!["config".into(), format!("probe.k{i}"), i.to_string()]
        });
        for (i, ok) in ok.iter().enumerate() {
            if *ok {
                let got = arks(&root, &["config", "--get", &format!("probe.k{i}")]);
                assert_eq!(
                    String::from_utf8_lossy(&got.stdout).trim(),
                    i.to_string(),
                    "round {round}: `config probe.k{i}` exited 0 but the key is missing"
                );
            }
        }
        assert!(
            ok.iter().any(|ok| *ok),
            "round {round}: no writer succeeded"
        );
        assert!(!root.join(".git/config.lock").exists(), "stale config.lock");
    }
}

#[test]
fn a_held_lock_fails_the_writer_and_is_left_alone() {
    let (_dir, root) = repo();
    fs::write(root.join("f"), "x\n").unwrap();

    fs::write(root.join(".git/index.lock"), "").unwrap();
    assert!(!arks(&root, &["add", "f"]).status.success());
    assert!(
        root.join(".git/index.lock").exists(),
        "foreign lock removed"
    );
    fs::remove_file(root.join(".git/index.lock")).unwrap();
    // A dry run writes nothing and leaves no lock behind.
    stdout(&root, &["add", "-n", "f"]);
    assert!(!root.join(".git/index.lock").exists());
    stdout(&root, &["add", "f"]);
    assert!(!root.join(".git/index.lock").exists());

    fs::write(root.join(".git/config.lock"), "").unwrap();
    let cfg = arks(&root, &["config", "probe.a", "1"]);
    assert_eq!(cfg.status.code(), Some(255));
    assert!(
        root.join(".git/config.lock").exists(),
        "foreign lock removed"
    );
    fs::remove_file(root.join(".git/config.lock")).unwrap();
    // A write that changes nothing (unset of a missing key) releases the lock.
    assert!(
        !arks(&root, &["config", "--unset", "probe.none"])
            .status
            .success()
    );
    assert!(!root.join(".git/config.lock").exists());
    stdout(&root, &["config", "probe.a", "1"]);
    assert_eq!(stdout(&root, &["config", "--get", "probe.a"]).trim(), "1");
}
