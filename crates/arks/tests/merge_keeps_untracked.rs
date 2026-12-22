//! `merge`, `cherry-pick`, `revert` and `rebase` leave a file alone that git
//! does not track (#1236).
//!
//! A path is removed from the work tree only when our side of the merge has
//! it. The usual way to such a file is `git rm --cached <file>` plus a commit.
//! Every case runs with arks and, as a test oracle, with stock git; the exit
//! code, the index and the status have to be equal.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use tempfile::TempDir;

const DATE: &str = "2026-01-01T00:00:00Z";
const MINE: &str = "mine\n";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    Arks,
    StockGit,
}

struct Repo {
    tool: Tool,
    dir: PathBuf,
    _tmp: TempDir,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn tools() -> Vec<Tool> {
    // arks-oracle: stock git is invoked strictly as a test oracle.
    if Command::new("git").arg("--version").output().is_ok() {
        vec![Tool::Arks, Tool::StockGit]
    } else {
        eprintln!("SKIP oracle half: no stock git");
        vec![Tool::Arks]
    }
}

impl Repo {
    /// `main` with one commit: the files `c` and `d`.
    fn new(tool: Tool) -> Self {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("r");
        fs::create_dir_all(&dir).unwrap();
        let r = Self {
            tool,
            dir,
            _tmp: tmp,
        };
        r.ok(&["init", "-q", "-b", "main"]);
        r.ok(&["config", "core.autocrlf", "false"]);
        r.write("c", "c\n1\n2\n3\n4\n5\n");
        r.write("d", "d\n");
        r.commit("base");
        r
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = match self.tool {
            Tool::Arks => Command::new(env!("CARGO_BIN_EXE_arks")),
            Tool::StockGit => Command::new("git"),
        };
        cmd.current_dir(&self.dir)
            .args(args)
            .env("ARKS_PERSONALITY", "git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("LC_ALL", "C")
            .env("GIT_EDITOR", "true")
            .env("GIT_AUTHOR_NAME", "p")
            .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
            .env("GIT_COMMITTER_NAME", "p")
            .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
            .env("GIT_AUTHOR_DATE", DATE)
            .env("GIT_COMMITTER_DATE", DATE)
            .output()
            .expect("spawn")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{:?} {args:?}: {}{}",
            self.tool,
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    }

    fn write(&self, name: &str, body: &str) {
        fs::write(self.dir.join(name), body).unwrap();
    }

    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.dir.join(name)).ok()
    }

    fn commit(&self, subject: &str) {
        self.ok(&["add", "-A"]);
        self.ok(&["commit", "-q", "-m", subject]);
    }

    /// A branch from `main` whose commit adds the file `name`.
    fn branch_adding(&self, branch: &str, name: &str) {
        self.ok(&["checkout", "-q", "-b", branch, "main"]);
        self.write(name, "new\n");
        self.commit(name);
        self.ok(&["checkout", "-q", "main"]);
    }

    /// A branch from `main` that deletes `c` and, with `name`, adds a file.
    fn branch_deleting(&self, branch: &str, name: Option<&str>) {
        self.ok(&["checkout", "-q", "-b", branch, "main"]);
        self.ok(&["rm", "-q", "c"]);
        if let Some(n) = name {
            self.write(n, "new\n");
        }
        self.commit("delete c");
    }

    /// Take `c` out of version control on the current branch, keep the file.
    fn stop_tracking(&self) {
        self.ok(&["rm", "-q", "--cached", "c"]);
        self.ok(&["commit", "-q", "-m", "stop tracking c"]);
        self.write("c", MINE);
    }
}

/// Run `prepare` and `args` with every tool. The file `c` stays, the exit code
/// is 0, and arks and stock git leave the same index and status.
fn keeps(prepare: impl Fn(&Repo), args: &[&str]) {
    let mut seen = Vec::new();
    for tool in tools() {
        let r = Repo::new(tool);
        prepare(&r);
        let out = r.run(args);
        let shown = text(&out.stdout) + &text(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{tool:?} {args:?}: {shown}");
        assert_eq!(r.read("c").as_deref(), Some(MINE), "{tool:?} {args:?}");
        seen.push((
            r.ok(&["ls-files", "-s"]),
            r.ok(&["status", "--porcelain"]),
            r.ok(&["log", "-1", "--format=%s %T"]),
        ));
    }
    if let [arks, git] = seen.as_slice() {
        assert_eq!(arks, git, "arks (left) and stock git (right): {args:?}");
    }
}

#[test]
fn our_side_stopped_tracking_the_file() {
    let prepare = |r: &Repo| {
        r.branch_adding("other", "w");
        r.stop_tracking();
    };
    keeps(prepare, &["merge", "-m", "m", "other"]);
    keeps(
        prepare,
        &["pull", "-q", "--no-rebase", "--no-edit", ".", "other"],
    );
    keeps(prepare, &["cherry-pick", "other"]);
    keeps(
        |r| {
            r.write("w", "new\n");
            r.commit("w");
            r.stop_tracking();
        },
        &["revert", "--no-edit", "HEAD~1"],
    );
}

#[test]
fn both_sides_deleted_the_file() {
    keeps(
        |r| {
            r.branch_deleting("other", Some("w"));
            r.ok(&["checkout", "-q", "main"]);
            r.stop_tracking();
        },
        &["merge", "-m", "m", "other"],
    );
}

#[test]
fn a_new_file_has_the_old_name_of_a_rename() {
    let renamed = |r: &Repo| {
        r.ok(&["mv", "c", "renamed"]);
        r.ok(&["commit", "-q", "-m", "rename c"]);
        r.write("c", MINE);
    };
    // Only our side renamed it.
    keeps(
        |r| {
            r.branch_adding("other", "w");
            renamed(r);
        },
        &["merge", "-m", "m", "other"],
    );
    // Both sides renamed it to the same name.
    keeps(
        |r| {
            r.ok(&["checkout", "-q", "-b", "other"]);
            r.ok(&["mv", "c", "renamed"]);
            r.write("w", "new\n");
            r.commit("rename c, add w");
            r.ok(&["checkout", "-q", "main"]);
            renamed(r);
        },
        &["merge", "-m", "m", "other"],
    );
}

#[test]
fn a_replayed_commit_deletes_a_file_the_new_base_does_not_have() {
    keeps(
        |r| {
            r.branch_deleting("base", None);
            r.branch_deleting("work", Some("w"));
            r.write("c", MINE);
        },
        &["rebase", "base"],
    );
    keeps(
        |r| {
            r.branch_deleting("base", None);
            r.ok(&["checkout", "-q", "main"]);
            r.write("d", "d\nd\n");
            r.commit("d");
            r.branch_deleting("work", Some("w"));
            r.write("c", MINE);
        },
        &["rebase", "--onto", "base", "work~1"],
    );
}

#[test]
fn no_commit_keeps_a_file_that_is_only_staged() {
    keeps(
        |r| {
            r.branch_adding("other", "w");
            r.ok(&["rm", "-q", "c"]);
            r.ok(&["commit", "-q", "-m", "delete c"]);
            r.write("c", MINE);
            r.ok(&["add", "c"]);
        },
        &["cherry-pick", "-n", "other"],
    );
}

/// The other half of the rule: what our side has still goes.
#[test]
fn a_tracked_file_is_still_removed() {
    for args in [
        &["merge", "-m", "m", "other"][..],
        &["cherry-pick", "other"],
    ] {
        for tool in tools() {
            let r = Repo::new(tool);
            r.branch_deleting("other", Some("w"));
            r.ok(&["checkout", "-q", "main"]);
            r.write("d", "d\nmain\n");
            r.commit("d");
            r.ok(args);
            assert_eq!(r.read("c"), None, "{tool:?} {args:?}");
            assert_eq!(r.ok(&["status", "--porcelain"]), "", "{tool:?} {args:?}");
        }
    }
    // Renamed on their side: the old name goes, the new one comes.
    for tool in tools() {
        let r = Repo::new(tool);
        r.ok(&["checkout", "-q", "-b", "other"]);
        r.ok(&["mv", "c", "renamed"]);
        r.ok(&["commit", "-q", "-m", "rename c"]);
        r.ok(&["checkout", "-q", "main"]);
        r.write("d", "d\nmain\n");
        r.commit("d");
        r.ok(&["merge", "-m", "m", "other"]);
        assert_eq!(r.read("c"), None, "{tool:?}");
        assert!(r.read("renamed").is_some(), "{tool:?}");
        assert_eq!(r.ok(&["status", "--porcelain"]), "", "{tool:?}");
    }
}

/// `am` never looked at the file; this pins it.
#[test]
fn am_keeps_the_file() {
    let r = Repo::new(Tool::Arks);
    r.branch_deleting("other", Some("w"));
    let patch = r.ok(&["format-patch", "--stdout", "-1"]);
    r.write("../m", &patch);
    r.ok(&["checkout", "-q", "main"]);
    r.stop_tracking();
    r.run(&["am", "-3", "../m"]);
    assert_eq!(r.read("c").as_deref(), Some(MINE));
}
