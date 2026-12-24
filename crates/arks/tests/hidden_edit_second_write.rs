//! An edit made in the second its entry was made, and a command that writes the index
//! twice: git has to see the edit afterwards.
//!
//! <https://git-scm.com/docs/racy-git>
#![cfg(unix)]

use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

fn sh(dir: &Path, script: &str) -> String {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .env("P", env!("CARGO_BIN_EXE_arks"))
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Edit `g`, with the same size, and give the file, its entry and the index one time in
/// the past. A new index file is younger than the entry then.
fn hide_an_edit(dir: &Path) {
    let set_time = |path: &str| {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let file = std::fs::File::options().write(true).open(dir.join(path));
        file.unwrap().set_modified(time).unwrap();
    };
    set_time("g");
    // The time of the inode cannot be set.
    sh(
        dir,
        "git config core.trustctime false; git add g; echo 5 > g",
    );
    set_time("g");
    set_time(".git/index");
    // Without the time of the index nothing shows the edit.
    let entry = sh(dir, "git ls-files --debug g");
    assert!(entry.contains("mtime: 1700000000:0"), "{entry}");
    assert!(entry.contains("size: 2\t"), "{entry}");
}

fn stock_git() -> bool {
    let there = Command::new("git").arg("--version").output().is_ok();
    if !there {
        eprintln!("stock git not installed; skipped");
    }
    there
}

/// The hook writes the index, and the command writes it again.
#[test]
fn git_sees_the_edit_after_a_hook_has_staged_a_file() {
    if !stock_git() {
        return;
    }
    for program in ["git", "$P"] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        sh(
            dir,
            "set -e; git init -q -b main .; echo 1 > f; echo 1 > g; git add .; git commit -qm base
             mkdir -p .git/hooks; printf '#!/bin/sh\necho h > h; git add h\n' > .git/hooks/pre-commit
             chmod +x .git/hooks/pre-commit; echo 2 > f; git add f",
        );
        hide_an_edit(dir);
        sh(dir, &format!("{program} commit -qm x"));
        let seen = sh(dir, "git status --porcelain g; git show HEAD:f HEAD:g");
        assert_eq!(seen, " M g\n2\n1\n", "{program}");
    }
}

#[test]
fn git_sees_the_edit_after_stash_index() {
    if !stock_git() {
        return;
    }
    let row = |staged: &str, command: &str| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        sh(
            dir,
            &format!(
                "set -e; git init -q -b main .; echo 1 > f; echo 1 > g; git add .
                 git commit -qm base; {staged}; git stash -q"
            ),
        );
        hide_an_edit(dir);
        sh(dir, &format!("$P {command}"));
        let seen = sh(
            dir,
            "git status --porcelain g; git commit -qam x; git show HEAD:g",
        );
        assert_eq!(seen, " M g\n5\n", "{staged} | {command}");
    };
    std::thread::scope(|scope| {
        for staged in ["git rm -q f", "echo 2 > f; git add f"] {
            for command in ["stash apply -q --index", "stash pop -q --index"] {
                scope.spawn(move || row(staged, command));
            }
        }
    });
}
