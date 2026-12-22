//! Which common ancestor `merge` and the other commands start from (#1371).
//!
//! A best common ancestor is one that is not an ancestor of another common ancestor.
//! Cite: <https://git-scm.com/docs/git-merge-base>. The expected values are those of
//! git 2.43.0.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Repo {
    _dir: TempDir,
    root: PathBuf,
}

impl Repo {
    /// `f` has the line `A`, then on `main` the line `B`. `side` starts at the first commit
    /// and has a file of its own; `topic` starts at the second.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("r");
        fs::create_dir(&root).unwrap();
        let r = Self { _dir: dir, root };
        r.ok(&["init", "-q", "-b", "main"]);
        r.commit("f", "A\n1\n2\n3\n4\n", 1);
        r.ok(&["branch", "side"]);
        r.commit("f", "B\n1\n2\n3\n4\n", 2);
        r.ok(&["branch", "topic"]);
        r.ok(&["checkout", "-q", "side"]);
        r.commit("s", "s\n", 3);
        r.ok(&["checkout", "-q", "main"]);
        r
    }

    fn run(&self, args: &[&str]) -> Output {
        arks(&self.root, args, 9)
    }

    fn ok(&self, args: &[&str]) -> String {
        let o = self.run(args);
        assert!(o.status.success(), "{args:?}: {o:?}");
        String::from_utf8(o.stdout).unwrap().trim_end().to_string()
    }

    fn commit(&self, file: &str, text: &str, hour: u32) {
        fs::write(self.root.join(file), text).unwrap();
        self.ok(&["add", file]);
        let o = arks(&self.root, &["commit", "-q", "-m", file], hour);
        assert!(o.status.success(), "{o:?}");
    }

    fn first_line(&self) -> String {
        let text = fs::read_to_string(self.root.join("f")).unwrap();
        text.lines().next().unwrap().to_string()
    }
}

fn arks(root: &Path, args: &[&str], hour: u32) -> Output {
    let date = format!("2026-01-01T0{hour}:00:00Z");
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command.args(args).current_dir(root);
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "T");
        command.env(format!("GIT_{who}_EMAIL"), "t@example.com");
        command.env(format!("GIT_{who}_DATE"), &date);
    }
    let command = command.env("ARKS_PERSONALITY", "git");
    command.output().unwrap()
}

/// `topic` takes the change back, and `main` merges the older branch `side`.
fn with_revert() -> Repo {
    let r = Repo::new();
    r.ok(&["merge", "-q", "--no-edit", "side"]);
    r.ok(&["checkout", "-q", "topic"]);
    r.commit("f", "A\n1\n2\n3\n4\n", 5);
    r
}

#[test]
fn merge_keeps_a_revert_when_the_other_side_merged_an_older_branch() {
    for command in [
        &["merge", "-q", "--no-edit", "main"][..],
        &["pull", "-q", "--no-rebase", "--no-edit", ".", "main"],
        &["rebase", "-q", "main"],
    ] {
        let r = with_revert();
        r.ok(command);
        assert_eq!(r.first_line(), "A", "{command:?}");
        assert!(r.root.join("s").exists(), "{command:?}");
    }
    let r = with_revert();
    r.ok(&["checkout", "-q", "main"]);
    r.ok(&["merge", "-q", "--no-edit", "topic"]);
    assert_eq!(r.first_line(), "A", "the other way round");
}

#[test]
fn a_merge_does_not_conflict_over_a_line_of_the_common_history() {
    let r = Repo::new();
    r.ok(&["merge", "-q", "--no-edit", "side"]);
    r.ok(&["checkout", "-q", "topic"]);
    r.commit("f", "C\n1\n2\n3\n4\n", 5);
    r.ok(&["merge", "-q", "--no-edit", "main"]);
    assert_eq!(r.first_line(), "C");
}

#[test]
fn diff_and_merge_tree_start_from_the_same_commit() {
    let r = with_revert();
    let names = r.ok(&["diff", "--name-only", "topic...main"]);
    assert_eq!(names, "s", "`f` did not change on `main` since the branch");
    let tree = r.ok(&["merge-tree", "--write-tree", "topic", "main"]);
    assert_eq!(
        r.ok(&["cat-file", "-p", &format!("{tree}:f")]),
        "A\n1\n2\n3\n4"
    );
}

#[test]
fn commits_with_one_line_of_history_or_none() {
    let r = Repo::new();
    assert_eq!(r.ok(&["diff", "--name-only", "main...topic"]), "");
    assert_eq!(r.ok(&["diff", "--name-only", "main~1...main"]), "f");
    assert_eq!(r.ok(&["diff", "--name-only", "main...main~1"]), "");
    r.ok(&["merge", "-q", "main~1"]);
    r.ok(&["checkout", "-q", "--orphan", "other"]);
    r.commit("o", "o\n", 4);
    let none = r.run(&["merge", "--no-edit", "main"]);
    let text = String::from_utf8_lossy(&none.stderr).into_owned();
    assert_eq!(none.status.code(), Some(128), "{text}");
    assert!(text.contains("unrelated histories"), "{text}");
}
