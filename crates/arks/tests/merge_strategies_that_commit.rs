//! `merge` and `pull` with `-s ours` and `-s subtree` always make a merge commit.
//!
//! Cite: `ours` and `subtree` under "MERGE STRATEGIES" in <https://git-scm.com/docs/git-merge>.
//! Every row was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

struct Place {
    _dir: TempDir,
    top: PathBuf,
}

impl Place {
    /// `main` is checked out. `p` and `q` have one commit more each, with a file of that name.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let top = dir.path().to_path_buf();
        let here = Self { _dir: dir, top };
        here.ok("init -q -b main .");
        here.commit("f");
        for name in ["p", "q"] {
            here.ok(&format!("switch -q -c {name} main"));
            here.commit(name);
        }
        here.ok("switch -q main");
        here
    }

    fn commit(&self, name: &str) {
        fs::write(self.top.join(name), "1\n").unwrap();
        self.ok(&format!("add {name}"));
        self.ok(&format!("commit -qm {name}"));
    }

    fn command(&self, program: &str, line: &str) -> Command {
        let mut command = Command::new(program);
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            command.env_remove(name);
        }
        let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
        command
            .args(line.split_whitespace())
            .current_dir(&self.top)
            .env("GIT_CONFIG_GLOBAL", config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "A")
            .env("GIT_COMMITTER_EMAIL", "a@example.com")
            .env("ARKS_PERSONALITY", "git");
        command
    }

    fn ok(&self, line: &str) -> String {
        let out = self.command(ARKS, line).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{line}: {err}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn parents(&self) -> usize {
        self.ok("log -1 --format=%p").split_whitespace().count()
    }

    fn has(&self, name: &str) -> bool {
        Path::new(&self.top).join(name).exists()
    }
}

#[test]
fn a_branch_ahead_is_merged_with_a_commit() {
    let lines = [
        ("merge --no-edit -s ours p", false),
        ("merge --no-edit -s subtree p", true),
        ("merge --no-edit -s ours --ff-only p", false),
        ("merge --no-edit -s subtree --ff-only p", true),
        ("-c merge.ff=only merge --no-edit -s ours p", false),
        ("pull -q -s ours . p", false),
        ("pull -q -s subtree . p", true),
        ("pull -q -s ours --ff-only . p", false),
        ("-c pull.ff=only pull -q -s ours . p", false),
    ];
    for (line, has_file) in lines {
        let place = Place::new();
        place.ok(line);
        assert_eq!(place.parents(), 2, "{line}");
        assert_eq!(place.has("p"), has_file, "{line}");
    }
}

/// A merge that stops before its commit keeps HEAD as the first parent, whichever program makes
/// the commit.
#[test]
fn a_merge_that_waits_keeps_its_first_parent() {
    let lines = [
        ("-s ours --no-commit p", 2),
        ("-s ours --no-commit p q", 3),
        ("-s subtree --no-commit p", 2),
        ("-s ours --signoff --no-commit p", 2),
    ];
    for (line, parents) in lines {
        for program in [ARKS, "git"] {
            let place = Place::new();
            place.ok(&format!("merge --no-edit {line}"));
            let mode = fs::read_to_string(place.top.join(".git/MERGE_MODE")).unwrap();
            assert_eq!(mode, "no-ff", "{line}");
            let mut commit = place.command(program, "commit -q --no-edit");
            assert!(commit.status().unwrap().success(), "{line}");
            assert_eq!(place.parents(), parents, "{line}, {program}");
        }
    }
}

/// So does one that a hook refuses.
#[cfg(unix)]
#[test]
fn a_merge_that_a_hook_refuses_keeps_its_first_parent() {
    use std::os::unix::fs::PermissionsExt;
    for (line, parents) in [("-s ours p", 2), ("-s ours p q", 3)] {
        let place = Place::new();
        let hook = place.top.join(".git/hooks/pre-merge-commit");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let mut merge = place.command(ARKS, &format!("merge --no-edit {line}"));
        assert_eq!(merge.status().unwrap().code(), Some(1), "{line}");
        let mut commit = place.command("git", "commit -q --no-edit --no-verify");
        assert!(commit.status().unwrap().success(), "{line}");
        assert_eq!(place.parents(), parents, "{line}");
    }
}

/// On a branch without a commit there is nothing to merge with: it starts at the other one.
#[test]
fn a_branch_without_a_commit_starts_at_the_other() {
    let lines = [
        ("-s ours p", true),
        ("-s subtree p", true),
        ("-s ours --no-commit p", true),
        ("-s ours --no-ff p", false),
    ];
    for (line, starts) in lines {
        let place = Place::new();
        place.ok("switch -q --orphan new");
        let mut merge = place.command(ARKS, &format!("merge --no-edit {line}"));
        assert_eq!(merge.output().unwrap().status.success(), starts, "{line}");
        assert_eq!(place.has("p"), starts, "{line}");
    }
}
