//! Both sides rename a file, and one of them has a new file with the name that the other chose:
//! no text is lost, and every file of the conflict is in the index (#1610).
//!
//! Primary: <https://git-scm.com/docs/git-merge>, <https://git-scm.com/docs/git-ls-files>
//! (`--stage`). The rows are measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "Merge Tester");
        command.env(format!("GIT_{who}_EMAIL"), "merge@example.com");
        command.env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    command
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `b` gets the name `to`, and `new` is a file of its own when it is named.
fn side(root: &Path, to: &str, added: &str, new: Option<&str>) {
    ok(root, &["mv", "b", to]);
    let mut text = fs::read_to_string(root.join(to)).unwrap();
    text.push_str(added);
    fs::write(root.join(to), text).unwrap();
    ok(root, &["add", to]);
    if let Some(new) = new {
        fs::write(root.join(new), "a new text\n").unwrap();
        ok(root, &["add", new]);
    }
    ok(root, &["commit", "-q", "-m", to]);
}

/// Exit code, index and files after `command`.
fn left(program: &str, command: &[&str], ours_is_new: bool, added: &str) -> String {
    let tmp = TempDir::new().unwrap();
    let root = &tmp.path().join("r");
    fs::create_dir(root).unwrap();
    ok(root, &["init", "-q", "-b", "main"]);
    let lines: String = (1..=20).map(|n| format!("{n}\n")).collect();
    fs::write(root.join("b"), lines).unwrap();
    ok(root, &["add", "b"]);
    ok(root, &["commit", "-q", "-m", "base"]);
    ok(root, &["checkout", "-q", "-b", "side"]);
    side(root, "theirs", "", (!ours_is_new).then_some("ours"));
    ok(root, &["checkout", "-q", "main"]);
    side(root, "ours", added, ours_is_new.then_some("theirs"));
    let code = run(program, root, command).status.code().unwrap();
    let index = ok(root, &["ls-files", "--stage"]);
    let names = index.lines().map(|line| {
        let (entry, path) = line.split_once('\t').unwrap();
        let mut fields = entry.split(' ').skip(1);
        let text = ok(root, &["cat-file", "blob", fields.next().unwrap()]);
        let new = if text.contains("a new text") { "*" } else { "" };
        format!("{path}:{}{new}", fields.next().unwrap())
    });
    let mut out = format!("{code} {}", names.collect::<Vec<_>>().join(" "));
    for name in ["b", "ours", "theirs"] {
        let text = fs::read_to_string(root.join(name)).unwrap_or_default();
        let both = (text.contains("20\n"), text.contains("a new text\n"));
        out.push_str(&format!(" {name}={both:?}"));
    }
    out
}

#[test]
fn a_new_file_with_the_name_of_a_rename_is_in_the_conflict() {
    let commands = [
        &["merge", "side"][..],
        &["merge", "-s", "recursive", "side"],
        &["cherry-pick", "side"],
        &["rebase", "side"],
    ];
    let has_git = Command::new("git").arg("--version").output().is_ok();
    for command in commands {
        for ours_is_new in [false, true] {
            for added in ["", "ours\n"] {
                let row = format!("{command:?} ours_is_new={ours_is_new} added={added:?}");
                let mine = left(ARKS, command, ours_is_new, added);
                assert!(mine.starts_with("1 b:1 "), "{row}: {mine}");
                assert_eq!(mine.matches('*').count(), 1, "{row}: {mine}");
                assert_eq!(mine.matches("(true, true)").count(), 1, "{row}: {mine}");
                if has_git {
                    let git = left("git", command, ours_is_new, added);
                    assert_eq!(mine, git, "{row}");
                }
            }
        }
    }
}
