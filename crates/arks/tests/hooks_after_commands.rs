//! The hooks that run after `pull`, `merge --squash`, `restore` and `worktree add` (#1940), and
//! what `pull --no-verify` leaves out.
//!
//! Cite: <https://git-scm.com/docs/githooks> and <https://git-scm.com/docs/git-merge>
//! (`--no-verify`). Every row was measured with git 2.43.0 and 2.56.1; the page does not name
//! the hook after `restore`. The hooks are scripts with modes, so these tests are for Unix only.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

struct Place {
    _dir: TempDir,
    /// The parent directory of the repository `r`, without symbolic links.
    top: PathBuf,
}

impl Place {
    /// `main` has the commit `z`, `side` the commit `s`, both on `base`; `ahead` is above `main`.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let top = dir.path().canonicalize().unwrap();
        fs::create_dir_all(top.join("r/sub")).unwrap();
        let here = Self { _dir: dir, top };
        here.ok("r", "init -q -b main");
        fs::write(here.top.join("r/sub/x"), "x\n").unwrap();
        for (branch, from, file) in [
            ("main", "", "base"),
            ("side", "main", "s"),
            ("main", "", "z"),
            ("ahead", "main", "g"),
        ] {
            if from.is_empty() {
                if file != "base" {
                    here.ok("r", &format!("checkout -q {branch}"));
                }
            } else {
                here.ok("r", &format!("checkout -q -b {branch} {from}"));
            }
            fs::write(here.top.join("r").join(file), "1\n").unwrap();
            here.ok("r", "add .");
            here.ok("r", &format!("commit -qm {file}"));
        }
        here.ok("r", "checkout -q main");
        for name in [
            "pre-merge-commit",
            "commit-msg",
            "post-merge",
            "post-checkout",
        ] {
            here.hook(name, "exit 0");
        }
        here
    }

    /// The hook `name` writes its name, its arguments and its directory, then does `end`.
    fn hook(&self, name: &str, end: &str) {
        let dir = self.top.join("r/.git/hooks");
        fs::create_dir_all(&dir).unwrap();
        let tell = "echo \"${0##*/} $* in ${PWD##*/} ${GIT_DIR-no} ${GIT_PREFIX-no}\" >>\"$LOG\"";
        fs::write(dir.join(name), format!("#!/bin/sh\n{tell}\n{end}\n")).unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn status(&self, cwd: &str, line: &str) -> Option<i32> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_PREFIX", "GIT_INDEX_FILE"] {
            command.env_remove(name);
        }
        for who in ["AUTHOR", "COMMITTER"] {
            command
                .env(format!("GIT_{who}_NAME"), "A")
                .env(format!("GIT_{who}_EMAIL"), "a@example.com");
        }
        let out = command
            .args(line.split(' '))
            .current_dir(self.top.join(cwd))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.top.join("no-config"))
            .env("ARKS_PERSONALITY", "git")
            .env("LOG", self.top.join("log"))
            .output()
            .unwrap();
        out.status.code()
    }

    fn ok(&self, cwd: &str, line: &str) {
        assert_eq!(self.status(cwd, line), Some(0), "{line}");
    }

    /// What the hooks wrote since the last time.
    fn log(&self) -> String {
        let log = fs::read_to_string(self.top.join("log")).unwrap_or_default();
        let _ = fs::remove_file(self.top.join("log"));
        log
    }
}

#[test]
fn post_merge_runs_after_a_pull_and_a_squash() {
    for (line, log) in [
        ("pull -q . ahead", "post-merge 0 in r no \n"),
        ("pull -q --rebase . ahead", "post-merge 0 in r no \n"),
        ("pull -q --squash . ahead", "post-merge 1 in r no \n"),
        (
            "pull -q --no-rebase --squash . side",
            "post-merge 1 in r no \n",
        ),
        ("merge -q --squash ahead", "post-merge 1 in r no \n"),
        ("merge -q --squash side", "post-merge 1 in r no \n"),
        ("pull -q . main", ""),
        ("merge -q --squash main", ""),
        ("merge -q --no-commit side", ""),
    ] {
        let place = Place::new();
        place.log();
        place.ok("r", line);
        assert_eq!(place.log(), log, "{line}");
    }
    // It cannot change the outcome.
    let place = Place::new();
    place.hook("post-merge", "exit 3");
    place.ok("r", "pull -q . ahead");
}

#[test]
fn pull_takes_no_verify_to_the_merge() {
    for hook in ["pre-merge-commit", "commit-msg"] {
        let place = Place::new();
        place.hook(hook, "exit 1");
        let line = "pull -q --no-rebase --no-edit . side";
        assert_eq!(place.status("r", line), Some(1), "{hook}");
        place.ok("r", "merge --abort");
        place.log();
        place.ok("r", &line.replace("--no-edit", "--no-edit --no-verify"));
        assert_eq!(place.log(), "post-merge 0 in r no \n", "{hook}");
    }
}

#[test]
fn post_checkout_runs_after_restore() {
    let place = Place::new();
    let head = fs::read_to_string(place.top.join("r/.git/refs/heads/main")).unwrap();
    let head = head.trim();
    place.log();
    let log = format!("post-checkout {head} {head} 0 in r no ");
    for line in [
        "restore base",
        "restore --staged base",
        "restore --source=ahead g",
    ] {
        place.ok("r", line);
        assert_eq!(place.log(), format!("{log}\n"), "{line}");
    }
    place.ok("r/sub", "restore x");
    assert_eq!(place.log(), format!("{log}sub/\n"));
    assert_eq!(place.status("r", "restore nope"), Some(1));
    assert_eq!(place.log(), "");
    place.hook("post-checkout", "exit 3");
    assert_eq!(place.status("r", "restore base"), Some(3));
}

#[test]
fn post_checkout_runs_in_the_new_work_tree() {
    let place = Place::new();
    let main = fs::read_to_string(place.top.join("r/.git/refs/heads/main")).unwrap();
    let log = |name: &str, prefix: &str| {
        let zeros = "0".repeat(40);
        format!(
            "post-checkout {zeros} {} 1 in {name} no {prefix}\n",
            main.trim()
        )
    };
    place.log();
    place.ok("r", "worktree add -q --detach ../a");
    assert_eq!(place.log(), log("a", ""));
    place.ok("r/sub", "worktree add -q --detach ../../b");
    assert_eq!(place.log(), log("b", "sub/"));
    place.ok("r", "--git-dir=.git worktree add -q --detach ../c");
    assert_eq!(place.log(), log("c", ""));
    place.ok("r", "worktree add -q --no-checkout --detach ../d");
    assert_eq!(place.log(), "");
    place.hook("post-checkout", "exit 3");
    let line = "worktree add -q --detach ../e";
    assert_eq!(place.status("r", line), Some(3));
    assert!(place.top.join("e/base").is_file());
}

/// A relative `core.hooksPath` counts from the work tree in which `worktree add` was called.
#[test]
fn a_relative_hooks_path_is_not_looked_for_in_the_new_work_tree() {
    let place = Place::new();
    let own = place.top.join("r/.git/hooks");
    fs::rename(own, place.top.join("r/own")).unwrap();
    for (cwd, new) in [("r", "../a"), ("r/sub", "../../b")] {
        place.log();
        let line = format!("-c core.hooksPath=own worktree add -q --detach {new}");
        place.ok(cwd, &line);
        assert!(place.log().starts_with("post-checkout "), "{cwd}");
    }
}
