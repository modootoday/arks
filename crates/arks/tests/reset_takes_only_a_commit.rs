//! `reset` moves a branch, so what it goes to has to be a commit. A tree is only good for the
//! form with paths.
//!
//! Cite: <https://git-scm.com/docs/git-reset>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
/// The tree without entries, <https://git-scm.com/docs/gitglossary> "tree object".
const EMPTY: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const MODES: [&str; 5] = ["--soft", "--mixed", "--hard", "--merge", "--keep"];

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Two commits, a tag of each kind, a staged and an unstaged edit and an untracked file.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    fs::create_dir(top.join("d")).unwrap();
    for (name, text) in [("a", "1\n"), ("d/f", "1\n")] {
        fs::write(top.join(name), text).unwrap();
    }
    git(top, &["add", "a", "d/f"]);
    git(top, &["commit", "-qm", "one"]);
    git(top, &["tag", "-a", "-m", "t", "of-a-commit"]);
    git(top, &["tag", "-a", "-m", "t", "of-a-tree", "HEAD^{tree}"]);
    fs::write(top.join("a"), "2\n").unwrap();
    git(top, &["commit", "-qam", "two"]);
    fs::write(top.join("a"), "staged\n").unwrap();
    git(top, &["add", "a"]);
    fs::write(top.join("d/f"), "edited\n").unwrap();
    fs::write(top.join("left"), "untracked\n").unwrap();
    dir
}

/// The branches with their commits, `HEAD`, the index and the files.
fn state(top: &Path) -> (String, String, String, Vec<Option<String>>) {
    let files = ["a", "d/f", "left"];
    let read = |name: &&str| fs::read_to_string(top.join(name)).ok();
    (
        git(top, &["for-each-ref"]),
        fs::read_to_string(top.join(".git/HEAD")).unwrap(),
        git(top, &["ls-files", "-s"]),
        files.iter().map(read).collect(),
    )
}

/// Run `reset` with both programs in the same repository. Returns the exit code, and whether
/// anything is changed.
fn reset(args: &[&str]) -> (Option<i32>, bool) {
    let mut all = vec!["reset"];
    all.extend(args);
    let mut seen = Vec::new();
    for program in ["git", ARKS] {
        let dir = repository();
        let before = state(dir.path());
        let out = run(program, dir.path(), &all);
        let after = state(dir.path());
        let mut error = String::from_utf8(out.stderr).unwrap();
        if args.contains(&"of-a-tree") {
            // git 2.43.0 gives the id of the tree there, 2.56.1 and arks that of the tag.
            let words = error.split(' ').map(|word| match word.len() {
                40 => "ID",
                _ => word,
            });
            error = words.collect::<Vec<_>>().join(" ");
        }
        let changed = before != after;
        seen.push(((out.status.code(), changed), error, out.stdout, after));
    }
    let ours = seen.pop().unwrap();
    assert_eq!(ours, seen[0], "reset {args:?}");
    ours.0
}

#[test]
fn a_tree_is_refused_and_nothing_changes() {
    for mode in MODES {
        for tree in [EMPTY, "main^{tree}"] {
            assert_eq!(reset(&[mode, tree]), (Some(128), false), "{mode} {tree}");
        }
    }
    for args in [&[EMPTY][..], &["main^{tree}"], &[EMPTY, "--"], &["HEAD:d"]] {
        assert_eq!(reset(args), (Some(128), false), "{args:?}");
    }
}

#[test]
fn another_object_than_a_commit_is_refused() {
    for mode in ["--soft", "--hard"] {
        for name in ["HEAD:a", "of-a-tree"] {
            assert_eq!(reset(&[mode, name]), (Some(128), false), "{mode} {name}");
        }
        let nowhere = "1".repeat(40);
        assert_eq!(reset(&[mode, &nowhere]), (Some(128), false), "{mode}");
    }
    assert_eq!(reset(&["HEAD:a", "--", "a"]), (Some(128), false));
}

#[test]
fn a_tag_leads_to_its_commit() {
    for mode in ["--soft", "--mixed", "--hard"] {
        assert_eq!(reset(&[mode, "of-a-commit"]), (Some(0), true), "{mode}");
    }
}

#[test]
fn a_tree_is_good_with_paths() {
    for tree in [EMPTY, "main^{tree}", "of-a-tree", "of-a-commit"] {
        assert_eq!(reset(&[tree, "--", "a"]), (Some(0), true), "{tree}");
    }
}
