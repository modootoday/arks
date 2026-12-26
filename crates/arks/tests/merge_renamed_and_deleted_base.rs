#![cfg(unix)]
//! One side renames a file and changes it, the other deletes it, and then each merges the other.
//! The next merge stops with a conflict about the file, and the change stays.
//!
//! The merge bases are merged first, and the renamed file has the old text in that merge. The
//! expected results are those of git 2.43.0 and 2.56.1, which run here too when git is installed.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    command.args(args).current_dir(root);
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "T");
        command.env(format!("GIT_{who}_EMAIL"), "t@example.com");
        command.env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_CONFIG_GLOBAL", root.join("no-config"));
    command.env("GIT_EDITOR", "true");
    command.env("ARKS_PERSONALITY", "git");
    command.output().unwrap()
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output().is_ok();
    let all = ["git", ARKS].into_iter();
    all.filter(|p| git || *p == ARKS).collect()
}

/// Twenty lines, the thirteenth of them changed or not.
fn text(is_changed: bool) -> String {
    let line = |n| match n {
        13 if is_changed => "changed\n".to_string(),
        _ => format!("line {n}\n"),
    };
    (1..=20).map(line).collect()
}

/// What a tree has at a name.
#[derive(Clone, Copy)]
enum Item {
    /// The text that the renamed files start from.
    Old,
    OldExecutable,
    Changed,
    Other,
    Link,
    Directory,
}

type Files = [(&'static str, Item)];

/// Makes `files` the whole index and work tree, and returns the tree.
fn tree(root: &Path, files: &Files) -> String {
    ok(root, &["read-tree", "--empty"]);
    for name in ["h", "i", "j", "k", "z"] {
        let path = root.join(name);
        if path.is_dir() && !path.is_symlink() {
            fs::remove_dir_all(path).unwrap();
        } else {
            let _ = fs::remove_file(path);
        }
    }
    for (name, item) in files {
        let path = root.join(name);
        match item {
            Item::Old => fs::write(&path, text(false)).unwrap(),
            Item::OldExecutable => {
                fs::write(&path, text(false)).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            Item::Changed => fs::write(&path, text(true)).unwrap(),
            Item::Other => fs::write(&path, "other\n").unwrap(),
            Item::Link => symlink("target", &path).unwrap(),
            Item::Directory => {
                fs::create_dir(&path).unwrap();
                fs::write(path.join("in"), "other\n").unwrap();
            }
        }
        ok(root, &["add", name]);
    }
    ok(root, &["write-tree"]).trim().to_string()
}

/// The commits `ours`, which has kept the renamed file, and `theirs`, which has not. The trees
/// are the first commit, the one with the rename, the one with the deletion, and `theirs`.
fn history(root: &Path, [base, renamed, deleted, theirs]: [&Files; 4]) -> [String; 2] {
    ok(root, &["init", "-q", "-b", "main"]);
    let commit = |files: &Files, parents: &[&String]| {
        let tree = tree(root, files);
        let mut args = vec!["commit-tree", &tree, "-m", "step"];
        for parent in parents {
            args.extend(["-p", parent.as_str()]);
        }
        ok(root, &args).trim().to_string()
    };
    let base = commit(base, &[]);
    let x = commit(renamed, &[&base]);
    let y = commit(deleted, &[&base]);
    [commit(renamed, &[&x, &y]), commit(theirs, &[&y, &x])]
}

/// Merges in both directions with each command. `beside` are the other files of the result.
fn check(name: &str, trees: [&Files; 4], beside: &[&str]) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let [ours, theirs] = history(root, trees);
    for (head, other, stage) in [(&ours, &theirs, 2), (&theirs, &ours, 3)] {
        for args in [
            &["merge", "--no-edit", other][..],
            &["pull", "-q", "--no-rebase", "--no-edit", ".", "other"],
            &["merge-tree", "--write-tree", "HEAD", other],
        ] {
            for program in programs() {
                ok(root, &["update-ref", "refs/heads/main", head]);
                ok(root, &["update-ref", "refs/heads/other", other]);
                ok(root, &["reset", "-q", "--hard"]);
                ok(root, &["clean", "-q", "-f", "-d"]);
                let out = run(program, root, args);
                let name = format!("{name}, {program} {args:?}, stage {stage}: {out:?}");
                assert_eq!(out.status.code(), Some(1), "{name}");
                let said = String::from_utf8_lossy(&out.stdout);
                let conflict = "CONFLICT (modify/delete): h deleted in";
                assert!(said.contains(conflict), "{name}");
                if args[0] == "merge-tree" {
                    for staged in [1, stage] {
                        assert!(said.contains(&format!(" {staged}\th\n")), "{name}");
                    }
                    let kept = format!("{}:h", said.lines().next().unwrap());
                    assert_eq!(ok(root, &["show", &kept]), text(true), "{name}");
                    continue;
                }
                let list = ok(root, &["ls-files", "-s"]);
                let found: Vec<&str> = list.lines().map(|line| &line[48..]).collect();
                let staged = [1, stage].map(|stage| format!("{stage}\th"));
                let rest = beside.iter().map(|path| format!("0\t{path}"));
                let expected: Vec<String> = staged.into_iter().chain(rest).collect();
                assert_eq!(found, expected, "{name}");
                let kept = fs::read_to_string(root.join("h")).unwrap();
                assert_eq!(kept, text(true), "{name}");
            }
        }
    }
}

/// The smallest history: one file, and one that nobody touches.
#[test]
fn a_changed_file_that_the_other_side_deleted_stays() {
    check(
        "smallest",
        [
            &[("k", Item::Old), ("z", Item::Other)],
            &[("h", Item::Changed), ("z", Item::Other)],
            &[("z", Item::Other)],
            &[("z", Item::Other)],
        ],
        &["z"],
    );
}

/// The same when one side has renamed another file with the old text to `j`, and `theirs` has
/// something else there.
#[test]
fn the_same_beside_another_renamed_file() {
    let rows: [(&str, &Files, &[&str]); 5] = [
        ("link", &[("j", Item::Link)], &["j"]),
        ("file", &[("j", Item::Other)], &["j"]),
        ("mode", &[("j", Item::OldExecutable)], &["j"]),
        ("gone", &[], &[]),
        ("directory", &[("j", Item::Directory)], &["j/in"]),
    ];
    for (name, theirs, beside) in rows {
        let base: &Files = &[("i", Item::Old), ("k", Item::Old)];
        let renamed: &Files = &[("h", Item::Changed), ("j", Item::Old)];
        check(name, [base, renamed, &[("i", Item::Old)], theirs], beside);
    }
}
