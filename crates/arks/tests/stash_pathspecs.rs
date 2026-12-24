//! What `stash push [--] <pathspec>...` stashes: git-stash(1) and gitglossary(7) "pathspec".
//! Each case runs in a new repository, and with stock git as well where it is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const VARIABLES: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in VARIABLES {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Pathspec Tester")
        .env("GIT_AUTHOR_EMAIL", "pathspec@example.com")
        .env("GIT_COMMITTER_NAME", "Pathspec Tester")
        .env("GIT_COMMITTER_EMAIL", "pathspec@example.com")
        .output()
        .expect("spawn")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `a.txt`, `b.txt`, `d/a.txt` and `d/c` are edited, `k` is staged for deletion, and `u.txt`
/// and `n/w` are untracked.
fn repository(root: &Path) {
    fs::create_dir_all(root.join("d")).unwrap();
    fs::create_dir_all(root.join("n")).unwrap();
    ok(root, &["init", "-q", "-b", "main", "."]);
    for name in ["a.txt", "b.txt", "d/a.txt", "d/c", "k"] {
        fs::write(root.join(name), "one\n").unwrap();
    }
    ok(root, &["add", "."]);
    ok(root, &["commit", "-q", "-m", "one"]);
    for name in ["a.txt", "b.txt", "d/a.txt", "d/c"] {
        fs::write(root.join(name), "edited by hand\n").unwrap();
    }
    ok(root, &["rm", "-q", "k"]);
    fs::write(root.join("u.txt"), "new\n").unwrap();
    fs::write(root.join("n/w"), "new\n").unwrap();
}

/// What a run leaves: the changed paths that are gone from the work tree and the index, those
/// that the entry records, and the message of a refusal.
#[derive(Debug, PartialEq)]
struct Left {
    taken_out: String,
    recorded: String,
    message: String,
}

fn push_by(program: &str, dir: &str, args: &[&str]) -> Left {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    let changed = |root: &Path| -> Vec<String> {
        let text = ok(root, &["status", "--porcelain", "-uall"]);
        text.lines().map(|line| line[3..].to_string()).collect()
    };
    let before = changed(&root);
    let out = run(program, &root.join(dir), args);
    let after = changed(&root);
    let taken_out: Vec<String> = before.into_iter().filter(|p| !after.contains(p)).collect();
    let stashed = root.join(".git/refs/stash").exists();
    let mut recorded: Vec<String> = Vec::new();
    if stashed {
        let text = ok(&root, &["diff", "--name-only", "stash^", "stash"]);
        recorded.extend(text.lines().map(str::to_string));
        let parents = ok(&root, &["rev-list", "--parents", "-n", "1", "stash"]);
        if parents.split_whitespace().count() == 4 {
            let text = ok(&root, &["ls-tree", "-r", "--name-only", "stash^3"]);
            recorded.extend(text.lines().map(str::to_string));
        }
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let message = if out.status.success() {
        String::new()
    } else {
        // git 2.43.0 ends with 1 for some refusals, 2.56.1 with 128.
        let status = out.status.code();
        assert!(
            status == Some(128) || program != ARKS,
            "{args:?}: {status:?} {err}"
        );
        err.trim_end().replace("prefix:", "").replace(":(,", ":(")
    };
    Left {
        taken_out: taken_out.join(" "),
        recorded: recorded.join(" "),
        message,
    }
}

fn push_in(dir: &str, args: &[&str]) -> Left {
    let arks = push_by(ARKS, dir, args);
    if Command::new("git").arg("--version").output().is_ok() {
        assert_eq!(arks, push_by("git", dir, args), "git: {args:?}");
    }
    arks
}

/// The paths are recorded and taken out, and the run ends with 0. An entry records the whole
/// index, so the staged deletion of `k` is in each one, also where `k` stays as it is.
fn takes(args: &[&str], paths: &str) {
    let left = push_in("", args);
    assert_eq!(left.message, "", "{args:?}");
    assert_eq!(left.taken_out, paths, "{args:?}");
    let mut recorded: Vec<&str> = left.recorded.split_whitespace().collect();
    assert_eq!(recorded.contains(&"k"), !paths.is_empty(), "{args:?}");
    recorded.retain(|path| *path != "k" || paths.split(' ').any(|p| p == "k"));
    assert_eq!(recorded.join(" "), paths, "{args:?}");
}

/// Nothing is recorded, and nothing changes.
fn refuses(dir: &str, args: &[&str], name: &str) {
    let message = format!(
        "error: pathspec '{name}' did not match any file(s) known to git\nDid you forget to 'git add'?"
    );
    let left = push_in(dir, args);
    assert_eq!(left.message, message, "{args:?}");
    assert_eq!(
        (left.taken_out, left.recorded),
        Default::default(),
        "{args:?}"
    );
}

#[test]
fn a_pattern_for_directories_takes_no_file() {
    refuses("", &["stash", "push", "--", "*/"], ":(0)*/");
    refuses("", &["stash", "push", "--", "a.txt/"], ":(0)a.txt/");
    refuses("", &["stash", "push", "--", "a.txt", "*/"], ":(0)*/");
    takes(&["stash", "push", "-u", "--", "*/"], "");
}

#[test]
fn an_argument_has_to_match_the_index() {
    refuses("", &["stash", "push", "--", "nope"], ":(0)nope");
    refuses("", &["stash", "push", "--", "a.txt", "nope"], ":(0)nope");
    refuses("", &["stash", "push", "--", "u.txt"], ":(0)u.txt");
    // It is staged for deletion, so the index does not have it.
    refuses("", &["stash", "push", "--", "k"], ":(0)k");
    refuses("d", &["stash", "push", "--", "b.txt"], ":(2)d/b.txt");
    refuses("d", &["stash", "push", "--", "../x"], ":(0)x");
    refuses("d", &["stash", "push", "--", ":/x"], ":(top,0)x");
    refuses("d", &["stash", "push", "--", ":(icase)x"], ":(icase,2)d/x");
}

#[test]
fn patterns_and_magic_select_as_in_git() {
    takes(&["stash", "push", "--", "a.txt"], "a.txt");
    takes(&["stash", "push", "--", "d"], "d/a.txt d/c");
    takes(&["stash", "push", "--", "d/"], "d/a.txt d/c");
    takes(&["stash", "push", "--", "*.txt"], "a.txt b.txt d/a.txt");
    takes(&["stash", "push", "--", ":(glob)*.txt"], "a.txt b.txt");
    takes(&["stash", "push", "--", ":(icase)B.TXT"], "b.txt");
    takes(&["stash", "push", "--", ".", ":!d"], "a.txt b.txt k");
    takes(&["stash", "push", "--", ":!*.txt"], "d/c k");
    takes(
        &["stash", "push", "-u", "--", "u.txt", "b.txt"],
        "b.txt u.txt",
    );
    takes(&["stash", "push", "-u", "--", "n"], "n/w");
}

#[test]
fn the_global_options_hold() {
    takes(
        &["--glob-pathspecs", "stash", "push", "--", "*.txt"],
        "a.txt b.txt",
    );
    takes(
        &["--icase-pathspecs", "stash", "push", "--", "B.TXT"],
        "b.txt",
    );
    let literal = ["--literal-pathspecs", "stash", "push", "--", "*.txt"];
    refuses("", &literal, "*.txt");
}

/// With `-u` the entry is recorded, and the work tree stays as it is.
#[test]
fn an_argument_without_a_path_leaves_the_work_tree_alone() {
    let left = push_in("", &["stash", "push", "-u", "--", "u.txt", "nope"]);
    let message = "fatal: pathspec ':(0)nope' did not match any files";
    assert_eq!(left.message, message);
    assert_eq!(left.taken_out, "");
    assert_eq!(left.recorded, "k u.txt");
}
