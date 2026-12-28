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

    fn command(&self, cwd: &str, line: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_PREFIX", "GIT_INDEX_FILE"] {
            command.env_remove(name);
        }
        for who in ["AUTHOR", "COMMITTER"] {
            command
                .env(format!("GIT_{who}_NAME"), "A")
                .env(format!("GIT_{who}_EMAIL"), "a@example.com");
        }
        command
            .args(line.split_whitespace())
            .current_dir(self.top.join(cwd))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.top.join("no-config"))
            .env("ARKS_PERSONALITY", "git")
            .env("LOG", self.top.join("log"));
        command
    }

    fn status(&self, cwd: &str, line: &str) -> Option<i32> {
        self.command(cwd, line).output().unwrap().status.code()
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

#[test]
fn a_merge_of_several_commits_runs_its_hooks() {
    let before = "pre-merge-commit  in r no \ncommit-msg .git/MERGE_MSG in r no \n";
    for (line, before, log) in [
        (
            "merge -q --no-edit side ahead",
            before,
            "post-merge 0 in r no \n",
        ),
        (
            "merge -q -s ours --no-edit side ahead",
            before,
            "post-merge 0 in r no \n",
        ),
        (
            "merge -q --no-verify --no-edit side ahead",
            "",
            "post-merge 0 in r no \n",
        ),
        (
            "merge -q --squash side ahead",
            "",
            "post-merge 1 in r no \n",
        ),
        (
            "pull -q --squash --no-rebase . side ahead",
            "",
            "post-merge 1 in r no \n",
        ),
        ("merge -q --no-commit side ahead", "", ""),
        ("merge -q --squash main main~1", "", ""),
    ] {
        let place = Place::new();
        place.log();
        place.ok("r", line);
        assert_eq!(place.log(), format!("{before}{log}"), "{line}");
    }
    for hook in ["pre-merge-commit", "commit-msg"] {
        let place = Place::new();
        place.hook(hook, "exit 1");
        let line = "merge -q --no-edit side ahead";
        assert_eq!(place.status("r", line), Some(1), "{hook}");
        let heads = fs::read_to_string(place.top.join("r/.git/MERGE_HEAD")).unwrap();
        assert_eq!(heads.lines().count(), 2, "{hook}");
        place.ok("r", "merge --abort");
    }
}

/// With a conflict there is the message of the squash, and no merge that waits for its commit.
#[test]
fn a_squash_of_several_commits_stops_at_a_conflict() {
    let place = Place::new();
    for branch in ["one", "two"] {
        place.ok("r", &format!("checkout -q -b {branch} main"));
        fs::write(place.top.join("r/base"), format!("{branch}\n")).unwrap();
        place.ok("r", &format!("commit -qam {branch}"));
    }
    place.ok("r", "checkout -q main");
    place.log();
    assert_eq!(place.status("r", "merge --squash one two"), Some(1));
    assert_eq!(place.log(), "post-merge 1 in r no \n");
    let file = |name: &str| fs::read_to_string(place.top.join("r/.git").join(name)).ok();
    assert_eq!(file("MERGE_HEAD"), None);
    assert_eq!(file("MERGE_MSG").unwrap(), "\n# Conflicts:\n#\tbase\n");
    let squash = file("SQUASH_MSG").unwrap();
    assert!(squash.contains("\n    one\n") && squash.contains("\n    two\n"));
}

/// `-q` leaves out the statistics, not what became of `HEAD` and of the commit.
#[test]
fn a_quiet_merge_tells_that_nothing_was_committed() {
    let squash = "Squash commit -- not updating HEAD\n";
    let stopped = "Automatic merge went well; stopped before committing as requested\n";
    for (line, out, err) in [
        ("merge -q --squash ahead", squash, ""),
        ("merge -q --squash side", squash, stopped),
        ("merge -q --no-commit side", "", stopped),
    ] {
        let place = Place::new();
        let seen = place.command("r", line).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&seen.stdout), out, "{line}");
        assert_eq!(String::from_utf8_lossy(&seen.stderr), err, "{line}");
    }
}

/// The hooks see the message without the end of its last line, `--cleanup` comes after them, and
/// a merge without a message stays open. One commit or several make no difference.
#[test]
fn a_merge_takes_the_message_that_its_hooks_leave() {
    let sign = "Signed-off-by: A <a@example.com>";
    for heads in ["side", "side ahead"] {
        for (hook, script, options, message) in [
            (
                "commit-msg",
                "printf '\\n\\nx\\n\\n\\n' >\"$1\"",
                "",
                "x\n".to_string(),
            ),
            ("commit-msg", "echo '# x' >\"$1\"", "", "# x\n".to_string()),
            (
                "commit-msg",
                "echo end >>\"$1\"",
                "--signoff",
                format!("m\n\n{sign}\nend\n"),
            ),
            (
                "prepare-commit-msg",
                "echo end >>\"$1\"",
                "",
                "mend\n".to_string(),
            ),
            (
                "prepare-commit-msg",
                "echo end >>\"$1\"",
                "--signoff",
                format!("m\n\n{sign}\nend\n"),
            ),
            (
                "prepare-commit-msg",
                "printf '\\n# note\\n' >>\"$1\"",
                "--cleanup=strip",
                "m\n".to_string(),
            ),
        ] {
            let place = Place::new();
            place.hook(hook, script);
            let line = format!("merge -q -m m {options} {heads}");
            place.ok("r", &line);
            let commit = place.command("r", "cat-file commit HEAD").output().unwrap();
            let commit = String::from_utf8(commit.stdout).unwrap();
            assert_eq!(
                commit.split_once("\n\n").unwrap().1,
                message,
                "{hook} {line}"
            );
            assert!(!place.top.join("r/.git/MERGE_HEAD").exists(), "{line}");
        }
        for (hook, script) in [
            ("commit-msg", ": >\"$1\""),
            ("prepare-commit-msg", ": >\"$1\""),
            ("prepare-commit-msg", "echo end >>\"$1\"; exit 1"),
        ] {
            let place = Place::new();
            place.hook(hook, script);
            let line = format!("merge -q --signoff -m m {heads}");
            assert_eq!(place.status("r", &line), Some(1), "{hook} {line}");
            let file = |name: &str| fs::read_to_string(place.top.join("r/.git").join(name));
            assert_eq!(file("MERGE_MSG").unwrap(), "m\n", "{hook} {line}");
            let count = heads.split(' ').count();
            assert_eq!(file("MERGE_HEAD").unwrap().lines().count(), count, "{line}");
        }
    }
}
