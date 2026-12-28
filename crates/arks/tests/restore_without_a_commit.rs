//! `restore` from a commit that cannot be read: nothing is changed, as in git.
//!
//! Cite: <https://git-scm.com/docs/git-restore>.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
/// No repository here has this commit.
const GONE: &str = "1111111111111111111111111111111111111111";

/// The tree without files. No repository here has it either, and it can be read all the same.
const NO_FILES: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// `answers` is what the command reads: `y` to every question of `--patch`.
fn run(program: &str, dir: &Path, args: &[&str], answers: &str) -> Output {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that refuses may have ended before it reads.
    let _ = child.stdin.take().unwrap().write_all(answers.as_bytes());
    child.wait_with_output().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args, "");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// What the branch names: nothing yet, or what its file says instead of the commit.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Branch {
    First,
    Orphan,
    /// The commit is there, its tree is not.
    NoTree,
    Holds(&'static str),
}

const BRANCHES: [Branch; 5] = [
    Branch::First,
    Branch::Orphan,
    Branch::Holds(""),
    Branch::Holds("damaged\n"),
    Branch::Holds(GONE),
];

/// `f` and `d/n` are staged, and `f` has an edit that is not.
fn repository(branch: Branch) -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    if branch != Branch::First {
        fs::write(top.join("f"), "recorded\n").unwrap();
        git(top, &["add", "f"]);
        git(top, &["commit", "-qm", "one"]);
    }
    if branch == Branch::Orphan {
        git(top, &["checkout", "-q", "--orphan", "new"]);
    }
    fs::create_dir(top.join("d")).unwrap();
    fs::write(top.join("d/n"), "new\n").unwrap();
    fs::write(top.join("f"), "staged\n").unwrap();
    git(top, &["add", "f", "d/n"]);
    fs::write(top.join("f"), "edited later\n").unwrap();
    if branch == Branch::NoTree {
        let tree = git(top, &["rev-parse", "HEAD^{tree}"]);
        let (start, rest) = tree.trim().split_at(2);
        let object = top.join(".git/objects").join(start).join(rest);
        fs::rename(object, top.join(".git/moved-away")).unwrap();
    }
    if let Branch::Holds(text) = branch {
        fs::write(top.join(".git/refs/heads/main"), text).unwrap();
    }
    dir
}

/// The index, and the files of the work tree.
fn state(top: &Path) -> (String, [Option<String>; 2]) {
    let files = ["f", "d/n"].map(|name| fs::read_to_string(top.join(name)).ok());
    (git(top, &["ls-files", "-s"]), files)
}

/// Run the command with both programs. Exit code, index and files have to be the same.
/// Returns whether anything was changed, the exit code and the last line of the error, without
/// the quotes that git 2.43 does not write.
fn both(branch: Branch, args: &[&str]) -> (bool, Option<i32>, String) {
    let mut seen = Vec::new();
    for program in ["git", ARKS] {
        let dir = repository(branch);
        let before = state(dir.path());
        let out = run(program, dir.path(), args, "y\ny\ny\n");
        let after = state(dir.path());
        let error = String::from_utf8(out.stderr).unwrap();
        let last = error.lines().last().unwrap_or_default().to_string();
        seen.push((before != after, out.status.code(), after, last));
    }
    let ours = seen.pop().unwrap();
    let stock = seen.pop().unwrap();
    let what = format!("{args:?} with {branch:?}");
    assert_eq!((ours.1, &ours.2), (stock.1, &stock.2), "{what}");
    (ours.0, ours.1, ours.3.replace('\'', ""))
}

/// The error for an object that is no tree. git 2.43 names what was asked for instead.
fn is_no_tree(error: &str, object: &str, name: &str) -> bool {
    error == format!("fatal: unable to read tree ({object})")
        || error == format!("fatal: reference is not a tree: {name}")
}

#[test]
fn nothing_is_restored_from_a_commit_that_is_not_there() {
    let places = [
        &["--staged"][..],
        &["--staged", "--worktree"],
        &["--source=HEAD"],
        &["--source=HEAD", "--staged"],
        &["--source=HEAD", "--staged", "--worktree"],
        &["--staged", "--overlay"],
        &["--staged", "--patch"],
        &["--staged", "--worktree", "--patch"],
        &["--source=HEAD", "--patch"],
    ];
    for branch in BRANCHES {
        let expected = |error: &str| match branch {
            Branch::Holds(GONE) => is_no_tree(error, GONE, "HEAD"),
            _ => error == "fatal: could not resolve HEAD",
        };
        for place in places {
            // A file, all files, a file that nobody knows, and no path.
            for paths in [&["f"][..], &["."], &["nosuch"], &[]] {
                let args = [&["restore"], place, paths].concat();
                let (changed, status, error) = both(branch, &args);
                assert_eq!((changed, status), (false, Some(128)), "{args:?} {branch:?}");
                assert!(expected(&error), "{args:?} {branch:?}: {error}");
            }
        }
    }
}

#[test]
fn a_source_that_is_no_tree_is_refused() {
    let orphan = Branch::Orphan;
    for source in ["nosuch", "", "main:nosuch"] {
        let source_option = format!("--source={source}");
        for extra in [
            &["f"][..],
            &["--staged", "f"],
            &["--staged", "--patch", "f"],
            &[],
        ] {
            let args = [&["restore", source_option.as_str()], extra].concat();
            let error = format!("fatal: could not resolve {source}");
            assert_eq!(both(orphan, &args), (false, Some(128), error), "{args:?}");
        }
    }
    let (changed, status, error) = both(orphan, &["restore", "--source=main:f", "--staged", "f"]);
    assert_eq!((changed, status), (false, Some(128)));
    let file = git(repository(orphan).path(), &["rev-parse", "main:f"]);
    assert!(is_no_tree(&error, file.trim(), "main:f"), "{error}");
}

#[test]
fn no_question_is_asked_about_a_tree_that_cannot_be_read() {
    let (changed, status, _) = both(Branch::NoTree, &["restore", "--staged", "--patch", "f"]);
    assert_eq!((changed, status), (false, Some(1)));
}

#[test]
fn a_source_that_is_there_is_taken() {
    for source in ["main", "main^{tree}", NO_FILES] {
        let source = format!("--source={source}");
        for args in [
            &["restore", source.as_str(), "--staged", "f"][..],
            &["restore", &source, "--staged", "--worktree", "."],
        ] {
            let (changed, status, _) = both(Branch::Orphan, args);
            assert_eq!((changed, status), (true, Some(0)), "{args:?}");
        }
    }
    let args = ["restore", "--source=main", "--staged", "--patch", "f"];
    let (changed, status, _) = both(Branch::Orphan, &args);
    assert_eq!((changed, status), (true, Some(0)));
}

#[test]
fn the_index_and_checkout_stay_as_they_were() {
    for branch in BRANCHES {
        for args in [
            &["restore", "f"][..],
            &["restore", "nosuch"],
            &["checkout", "--", "f"],
            &["checkout", "--", "nosuch"],
            &["checkout", "HEAD", "--", "f"],
            &["checkout", "HEAD", "--", "nosuch"],
            &["checkout", "-p", "HEAD", "--", "f"],
            &["checkout", "HEAD", "f"],
        ] {
            let (changed, _, _) = both(branch, args);
            assert_eq!(
                changed,
                matches!(args, [_, "f"] | [_, "--", "f"]),
                "{args:?}"
            );
        }
    }
}
