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

/// `main` and `topic` have merged each other, so that both the change of `f` to `B` and the
/// new file `t` are merge bases. Then `topic` takes the change back.
fn criss_cross(change: u32, file: u32) -> Repo {
    let r = Repo::new();
    r.ok(&["checkout", "-q", "main~1"]);
    r.commit("f", "B\n1\n2\n3\n4\n", change);
    r.ok(&["checkout", "-q", "-B", "topic", "side~1"]);
    r.commit("t", "t\n", file);
    r.ok(&["checkout", "-q", "-B", "main", "HEAD@{2}"]);
    r.ok(&["tag", "one"]);
    r.ok(&["merge", "-q", "--no-edit", "topic"]);
    r.ok(&["checkout", "-q", "topic"]);
    r.ok(&["merge", "-q", "--no-edit", "one"]);
    r.commit("f", "A\n1\n2\n3\n4\n", 7);
    r.ok(&["checkout", "-q", "main"]);
    r.commit("m", "m\n", 7);
    let bases = r.ok(&["merge-base", "--all", "main", "topic"]);
    assert_eq!(bases.lines().count(), 2, "{bases}");
    r
}

#[test]
fn several_merge_bases_are_merged_first() {
    for (change, file) in [(4, 5), (5, 4), (4, 4)] {
        for (into, from) in [("main", "topic"), ("topic", "main")] {
            let r = criss_cross(change, file);
            let what = format!("{from} into {into}, {change} and {file}");
            let tree = r.ok(&["merge-tree", "--write-tree", into, from]);
            r.ok(&["checkout", "-q", into]);
            // The merge leaves this file alone, so the edit does not stop it.
            fs::write(r.root.join("t"), "mine\n").unwrap();
            r.ok(&["merge", "-q", "--no-edit", from]);
            assert_eq!(r.first_line(), "A", "{what}");
            assert_eq!(r.ok(&["rev-parse", "HEAD^{tree}"]), tree, "{what}");
            let edit = fs::read_to_string(r.root.join("t")).unwrap();
            assert_eq!(edit, "mine\n", "{what}");
        }
    }
}

/// `p` in the first commit, in the two merge bases, and at the end of `main` and `topic`.
/// `None` is a directory with a file `x`.
fn bases_with(first: Option<&str>, bases: [Option<&str>; 2], ends: [Option<&str>; 2]) -> Repo {
    let r = Repo::new();
    let go = |branch: &str| {
        // A file does not take the place of the directory yet.
        let _ = fs::remove_dir_all(r.root.join("p"));
        r.ok(&["checkout", "-q", "-f", branch]);
    };
    let put = |text: Option<&str>, hour| {
        r.ok(&["rm", "-rfq", "--ignore-unmatch", "p"]);
        match text {
            Some(text) => r.commit("p", text, hour),
            None => {
                fs::create_dir(r.root.join("p")).unwrap();
                r.commit("p/x", "x\n", hour);
            }
        }
    };
    put(first, 3);
    r.ok(&["checkout", "-q", "-B", "topic"]);
    put(bases[1], 5);
    let topic = r.ok(&["rev-parse", "HEAD"]);
    go("main");
    put(bases[0], 4);
    let main = r.ok(&["rev-parse", "HEAD"]);
    for (branch, other, end) in [("main", &topic, ends[0]), ("topic", &main, ends[1])] {
        go(branch);
        r.ok(&["merge", "-q", "--no-edit", "-s", "ours", other]);
        r.commit(branch, "end\n", 6);
        if end != bases[usize::from(branch == "topic")] {
            put(end, 7);
        }
    }
    go("main");
    let all = r.ok(&["merge-base", "--all", "main", "topic"]);
    assert_eq!(all.lines().count(), 2, "{all}");
    r
}

#[test]
fn merge_bases_with_a_file_and_a_directory() {
    let r = bases_with(Some("p\n"), [None, Some("q\n")], [None, Some("q\n")]);
    let tree = r.ok(&["merge-tree", "--write-tree", "main", "topic"]);
    assert_eq!(r.ok(&["cat-file", "blob", &format!("{tree}:p")]), "q");
}

#[test]
fn merge_bases_with_two_binary_versions() {
    let [zero, one, two] = ["\0zero\n", "\0one\n", "\0two\n"].map(Some);
    let r = bases_with(zero, [one, two], [one, two]);
    let o = r.run(&["merge", "--no-edit", "topic"]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert_eq!(fs::read(r.root.join("p")).unwrap(), b"\0one\n");

    let r = bases_with(zero, [one, two], [zero, two]);
    r.ok(&["merge", "-q", "--no-edit", "topic"]);
    assert_eq!(fs::read(r.root.join("p")).unwrap(), b"\0two\n");
}
