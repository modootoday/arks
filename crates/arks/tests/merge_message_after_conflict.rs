//! The message given to `merge` is the message of the commit that ends the
//! merge, also when a conflict was in between.
//!
//! Cite: <https://git-scm.com/docs/git-merge> (`-m`, `-F`, `--continue`).

use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const STOCK_GIT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", STOCK_GIT)
        .env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap())
        .env("GIT_EDITOR", "true")
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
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

/// `main` and `side` changed the same line of `a`; `text` holds a message.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let write = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    write("a", "a\n");
    git(root, &["add", "a"]);
    git(root, &["commit", "-qm", "init"]);
    git(root, &["checkout", "-qb", "side"]);
    write("a", "side\n");
    git(root, &["commit", "-qam", "side"]);
    git(root, &["checkout", "-q", "main"]);
    write("a", "main\n");
    git(root, &["commit", "-qam", "main"]);
    write("text", "from a file\n\nwith a body\n");
    dir
}

/// What `MERGE_MSG` holds after the conflict, and the message of the commit.
fn messages(program: &str, options: &[&str], end: &[&str]) -> (String, String) {
    let dir = repository();
    let root = dir.path();
    let args: Vec<&str> = ["merge"]
        .iter()
        .chain(options)
        .chain(&["side"])
        .copied()
        .collect();
    let out = run(program, root, &args);
    assert_eq!(out.status.code(), Some(1), "{program} {args:?}: {out:?}");
    let kept = std::fs::read_to_string(root.join(".git").join("MERGE_MSG")).unwrap();
    std::fs::write(root.join("a"), "both\n").unwrap();
    git(root, &["add", "a"]);
    let out = run(program, root, end);
    assert!(out.status.success(), "{program} {end:?}: {out:?}");
    (kept, git(root, &["log", "-1", "--format=%B"]))
}

#[test]
fn a_conflict_does_not_lose_the_message() {
    for (options, first) in [
        (&["-m", "my text"][..], "my text\n"),
        (&["-m", "one", "-m", "two"], "one\n\ntwo\n"),
        (&["-m", "ends\n"], "ends\n"),
        (&["-F", "text"], "from a file\n\nwith a body\n"),
        (&["--no-ff", "--signoff", "-m", "my text"], "my text\n"),
        (&["--log", "-m", "my text"], "my text\n\n* side:\n  side\n"),
        (
            &["--log", "-F", "text"],
            "from a file\n\nwith a body\n\n* side:\n  side\n",
        ),
        (&["--log=0", "-m", "my text"], "my text\n"),
        (&["--log=0"], "Merge branch 'side'\n"),
        (&[], "Merge branch 'side'\n"),
    ] {
        for end in [
            &["commit", "-q", "--no-edit"][..],
            &["commit", "-q"],
            &["merge", "--continue"],
        ] {
            let ours = messages(ARKS, options, end);
            assert_eq!(ours, messages("git", options, end), "{options:?} {end:?}");
            assert!(ours.0.starts_with(first), "{options:?}: {ours:?}");
            assert!(ours.1.starts_with(first), "{options:?}: {ours:?}");
        }
    }
}

/// Without a conflict, too, the list of `--log` stands below a given message.
#[test]
fn a_given_message_gets_the_list_of_the_commits() {
    let made = |program: &str, options: &[&str]| {
        let dir = repository();
        let root = dir.path();
        git(root, &["reset", "-q", "--hard", "HEAD~1"]);
        let args = [&["merge", "-q", "--no-ff"], options, &["side"]].concat();
        let out = run(program, root, &args);
        assert!(out.status.success(), "{program} {options:?}: {out:?}");
        git(root, &["log", "-1", "--format=%B"])
    };
    let text = "from a file\n\nwith a body\n";
    for (options, message) in [
        (
            &["--log", "-m", "my text"][..],
            "my text\n\n* side:\n  side\n\n",
        ),
        (
            &["--log", "-F", "text"],
            &format!("{text}\n* side:\n  side\n\n"),
        ),
        (&["--log=0", "-F", "text"], &format!("{text}\n")),
        (&["--log=0", "-m", "my text"], "my text\n\n"),
    ] {
        assert_eq!(made(ARKS, options), message, "{options:?}");
        assert_eq!(made("git", options), message, "{options:?}");
    }
}
