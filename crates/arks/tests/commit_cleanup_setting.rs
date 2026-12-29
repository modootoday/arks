//! `commit.cleanup`: how `commit` and `merge` clean up a message without `--cleanup`, and the line
//! with the scissors in the message of a command that stopped. All as stock Git does it.
//! Cite: <https://git-scm.com/docs/git-config>, `commit.cleanup`; <https://git-scm.com/docs/git-merge>,
//! `--cleanup`.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const STOCK_GIT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
const CUT: &str = "# ------------------------ >8 ------------------------";

fn run(program: &str, dir: &Path, args: &[&str]) -> (i32, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "ARKS_EDITOR"] {
        command.env_remove(name);
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        // Leaves the text as it is.
        .env("GIT_EDITOR", "true")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", STOCK_GIT)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code().unwrap_or(-1), said)
}

fn git(dir: &Path, args: &[&str]) {
    let (code, said) = run("git", dir, args);
    assert_eq!(code, 0, "git {args:?}: {said}");
}

/// `main` with three commits to `f`, and `side`, which has another `f`. A change is staged.
fn repository() -> TempDir {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let commit = |text: &str| {
        fs::write(dir.join("f"), text).unwrap();
        git(dir, &["add", "f"]);
        git(dir, &["commit", "-q", "-m", text]);
    };
    git(dir, &["init", "-q", "-b", "main"]);
    commit("one");
    git(dir, &["checkout", "-q", "-b", "side"]);
    commit("side");
    git(dir, &["checkout", "-q", "main"]);
    commit("two");
    commit("three");
    let message = format!("\n\nsubject  \n\n\n# kept\nend\n{CUT}\nbelow\n\n");
    fs::write(dir.join(".git/message"), message).unwrap();
    temp
}

fn stage(dir: &Path) {
    fs::write(dir.join("f"), "four").unwrap();
    git(dir, &["add", "f"]);
}

/// The message of the last commit, byte for byte.
fn message(dir: &Path) -> String {
    let out = Command::new("git")
        .args(["cat-file", "commit", "HEAD"])
        .current_dir(dir)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    text.split_once("\n\n").unwrap().1.to_string()
}

#[test]
fn the_setting_counts_without_the_option() {
    let commit = &["commit", "-q", "-F", ".git/message"][..];
    let edited = &["commit", "-q", "-s", "-e", "-F", ".git/message"][..];
    let added = &[commit, &["-s", "--trailer", "a: b"]].concat()[..];
    let other = &["commit", "-q", "--cleanup=strip", "-F", ".git/message"][..];
    let merge = &["merge", "-q", "-s", "ours", "-F", ".git/message", "side"][..];
    for (value, args) in [
        ("strip", commit),
        ("whitespace", commit),
        ("verbatim", commit),
        ("scissors", commit),
        ("scissors", edited),
        ("scissors", other),
        ("default", added),
        ("strip", merge),
        ("verbatim", merge),
    ] {
        let after = |program: &str| {
            let temp = repository();
            let dir = temp.path();
            if args[0] == "commit" {
                stage(dir);
            }
            git(dir, &["config", "commit.cleanup", value]);
            let (code, said) = run(program, dir, args);
            assert_eq!(code, 0, "{program}, {value}, {args:?}: {said}");
            message(dir)
        };
        assert_eq!(after(ARKS), after("git"), "{value}, {args:?}");
    }
}

/// The names of the files begin with `#`. They are no part of the message, and what the next
/// commit adds to it stands above the line.
#[test]
fn a_stop_leaves_the_line_with_the_scissors() {
    let setting = "commit.cleanup=scissors";
    for (setting, args) in [
        (setting, &["merge", "-q", "side"][..]),
        (setting, &["merge", "-q", "--squash", "side"]),
        (setting, &["merge", "-q", "--cleanup=strip", "side"]),
        (setting, &["cherry-pick", "side"]),
        (setting, &["revert", "--no-edit", "HEAD~1"]),
        (setting, &["rebase", "-q", "side"]),
        ("a.b=c", &["merge", "-q", "--cleanup=scissors", "side"]),
        ("a.b=c", &["cherry-pick", "--cleanup=scissors", "side"]),
    ] {
        let after = |program: &str| {
            let temp = repository();
            let dir = temp.path();
            let set = ["-c", setting];
            let (code, _) = run(program, dir, &[&set, args].concat());
            assert_eq!(code, 1, "{program}, {args:?}");
            let left = fs::read_to_string(dir.join(".git/MERGE_MSG")).unwrap();
            stage(dir);
            let (code, said) = run(program, dir, &[&set[..], &["commit", "-q", "-s"]].concat());
            assert_eq!(code, 0, "{program}, {args:?}: {said}");
            (left, message(dir))
        };
        let arks = after(ARKS);
        assert_eq!(arks, after("git"), "{setting}, {args:?}");
        let (left, message) = arks;
        let asked = !args.contains(&"--cleanup=strip");
        assert_eq!(left.contains(CUT), asked, "{args:?}");
        assert!(message.contains("Signed-off-by: "), "{args:?}: {message}");
    }
}

#[test]
fn a_value_that_is_no_mode_stops_the_command() {
    for (setting, args) in [
        ("commit.cleanup=no", &["commit", "-q", "-m", "x"][..]),
        ("commit.cleanup=", &["commit", "-q", "-m", "x"]),
        ("commit.cleanup=no", &["merge", "-q", "side"]),
        ("commit.cleanup=no", &["merge", "-q", "HEAD~1"]),
        (
            "commit.cleanup=no",
            &["pull", "-q", "--no-rebase", ".", "side"],
        ),
        // Without a value it stops also what has the option.
        (
            "commit.cleanup",
            &["commit", "-q", "--cleanup=strip", "-m", "x"],
        ),
    ] {
        let after = |program: &str| {
            let temp = repository();
            let dir = temp.path();
            if args[0] == "commit" {
                stage(dir);
            }
            let (code, said) = run(program, dir, &[&["-c", setting], args].concat());
            assert!(!dir.join(".git/MERGE_HEAD").exists(), "{program} {args:?}");
            assert_eq!(message(dir), "three\n", "{program} {args:?}");
            let last = said.lines().last().unwrap_or_default().to_string();
            (code, last)
        };
        let arks = after(ARKS);
        assert_eq!(arks, after("git"), "{setting}, {args:?}");
        assert_eq!(arks.0, 128, "{setting}, {args:?}");
    }
}
