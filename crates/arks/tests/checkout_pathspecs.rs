//! Which files `checkout -- <pathspec>...` and `restore` write: git-checkout(1), git-restore(1)
//! and gitglossary(7) "pathspec". Each case runs in a new repository, and with stock git as well where it is installed.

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

/// The first commit has `old.txt`, the second one `new.txt`. `k` is staged for deletion,
/// `ix.txt` is staged, `u.txt` is untracked, and every tracked file is edited.
fn repository(root: &Path) {
    let write = |names: &[&str], text: &str| {
        for name in names {
            fs::write(root.join(name), text).unwrap();
        }
    };
    fs::create_dir_all(root.join("d")).unwrap();
    ok(root, &["init", "-q", "-b", "main", "."]);
    write(
        &["a.txt", "b.txt", "d/a.txt", "d/c", "k", "old.txt"],
        "one\n",
    );
    ok(root, &["add", "."]);
    ok(root, &["commit", "-q", "-m", "one"]);
    ok(root, &["rm", "-q", "old.txt"]);
    write(&["new.txt"], "two\n");
    ok(root, &["add", "."]);
    ok(root, &["commit", "-q", "-m", "two"]);
    ok(root, &["rm", "-q", "k"]);
    write(&["ix.txt"], "staged\n");
    ok(root, &["add", "ix.txt"]);
    let edited = ["a.txt", "b.txt", "d/a.txt", "d/c", "new.txt", "ix.txt"];
    write(&edited, "edited by hand\n");
    write(&["u.txt"], "untracked\n");
}

const ALL: [&str; 9] = [
    "a.txt", "b.txt", "d/a.txt", "d/c", "ix.txt", "k", "new.txt", "old.txt", "u.txt",
];

/// The files that a run wrote or deleted, or the message of a refusal, after which every file
/// has to be as it was.
fn written_by(program: &str, dir: &str, args: &[&str]) -> String {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    let files = || ALL.map(|name| fs::read(root.join(name)).ok());
    let before = files();
    let out = run(program, &root.join(dir), args);
    let after = files();
    let changed = (0..ALL.len()).filter(|&i| before[i] != after[i]);
    let changed: Vec<&str> = changed.map(|i| ALL[i]).collect();
    if out.status.success() {
        return changed.join(" ");
    }
    assert_eq!(out.status.code(), Some(1), "{args:?}");
    assert!(changed.is_empty(), "{args:?} wrote {changed:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    let known = " did not match any file(s) known to git";
    err.trim_end().replace(known, "").replace("error: ", "")
}

fn written_in(dir: &str, args: &[&str]) -> String {
    let arks = written_by(ARKS, dir, args);
    if Command::new("git").arg("--version").output().is_ok() {
        assert_eq!(arks, written_by("git", dir, args), "git: {args:?}");
    }
    arks
}

fn written(args: &[&str]) -> String {
    written_in("", args)
}

#[test]
fn a_file_name_with_a_slash_overwrites_no_edit() {
    for command in [
        &["checkout", "--"][..],
        &["checkout"],
        &["restore"],
        &["checkout", "HEAD", "--"],
    ] {
        let with = |name| written(&[command, &[name]].concat());
        assert_eq!(with("a.txt/"), "pathspec 'a.txt/'");
        assert_eq!(with("*/"), "pathspec '*/'");
        assert_eq!(with("d/"), "d/a.txt d/c");
    }
}

#[test]
fn every_argument_without_a_file_is_told() {
    let both = "pathspec 'x'\npathspec 'y'";
    assert_eq!(written(&["checkout", "--", "x", "a.txt", "y"]), both);
    assert_eq!(written(&["checkout", "x", "a.txt", "y"]), both);
    assert_eq!(written(&["restore", "x", "a.txt", "y"]), both);
    assert_eq!(written(&["restore", "u.txt"]), "pathspec 'u.txt'");
    assert_eq!(written_in("d", &["restore", "b.txt"]), "pathspec 'b.txt'");
}

#[test]
fn patterns_and_magic_select_as_in_git() {
    let index = "a.txt b.txt d/a.txt ix.txt new.txt";
    assert_eq!(written(&["checkout", "--", "*.txt"]), index);
    assert_eq!(written(&["checkout", "*.txt"]), index);
    assert_eq!(written(&["restore", "*.txt"]), index);
    let top = "a.txt b.txt ix.txt new.txt";
    assert_eq!(written(&["restore", ":(glob)*.txt"]), top);
    assert_eq!(written(&["restore", ".", ":!d"]), top);
    assert_eq!(written(&["restore", ":!*.txt"]), "d/c");
    assert_eq!(written(&["restore", ":(icase)D/A.TXT"]), "d/a.txt");
    assert_eq!(written_in("d", &["restore", "*.txt"]), "d/a.txt");
    assert_eq!(written_in("d", &["restore", ":/b.txt"]), "b.txt");
}

#[test]
fn a_path_is_looked_up_in_the_source() {
    let from = |options: &[&str], path| written(&[options, &["--", path]].concat());
    let overlay = ["checkout", "HEAD~"];
    assert_eq!(from(&overlay, "*.txt"), "a.txt b.txt d/a.txt old.txt");
    assert_eq!(from(&overlay, "new.txt"), "pathspec 'new.txt'");
    assert_eq!(from(&overlay, "k"), "k");
    let exact = ["restore", "-s", "HEAD~"];
    assert_eq!(from(&exact, "n*"), "new.txt");
    assert_eq!(from(&exact, "[io]*"), "ix.txt old.txt");
    let staged = ["restore", "--staged", "--worktree"];
    assert_eq!(from(&staged, "[ik]*"), "ix.txt k");
}

#[test]
fn the_global_options_hold() {
    let args = ["--glob-pathspecs", "checkout", "--", "*.txt"];
    assert_eq!(written(&args), "a.txt b.txt ix.txt new.txt");
    let args = ["--literal-pathspecs", "restore", "*.txt"];
    assert_eq!(written(&args), "pathspec '*.txt'");
    let args = ["--icase-pathspecs", "restore", "A.TXT"];
    assert_eq!(written(&args), "a.txt");
    // A literal argument counts from the current directory, a magic one is a plain name.
    let args = ["--literal-pathspecs", "checkout", "--", "a.txt"];
    assert_eq!(written_in("d", &args), "d/a.txt");
    let args = ["--literal-pathspecs", "restore", ":/a.txt"];
    assert_eq!(written_in("d", &args), "pathspec ':/a.txt'");
}

/// Only exclusions: everything else in the whole work tree, also below a directory.
#[test]
fn only_exclusions_start_from_the_whole_work_tree() {
    let rest = "a.txt b.txt ix.txt new.txt";
    assert_eq!(written_in("d", &["restore", "--", ":!."]), rest);
    assert_eq!(written_in("d", &["checkout", "--", ":!."]), rest);
}

/// A file of the source tree that an exclusion takes out counts for no argument, so the command
/// is refused and writes nothing. A file of the index counts.
#[test]
fn an_excluded_file_of_the_tree_counts_for_no_argument() {
    let from = |options: &[&str], paths: &[&str]| written(&[options, &["--"], paths].concat());
    let head = ["checkout", "HEAD"];
    assert_eq!(
        from(&head, &["a.txt", "b.txt", ":!b.txt"]),
        "pathspec 'b.txt'"
    );
    let both = "pathspec 'b.txt'\npathspec ':!b.txt'";
    assert_eq!(from(&head, &["b.txt", ":!b.txt"]), both);
    let old = ["checkout", "--no-overlay", "HEAD~"];
    assert_eq!(from(&old, &["a.txt", "b.txt", ":!b.txt"]), "a.txt");
    assert_eq!(
        from(&old, &["a.txt", "old.txt", ":!old.txt"]),
        "pathspec 'old.txt'"
    );
    let restore = ["restore", "-s", "HEAD~"];
    assert_eq!(
        from(&restore, &["a.txt", "old.txt", ":!old.txt"]),
        "pathspec 'old.txt'"
    );
    assert_eq!(from(&["restore"], &["a.txt", "b.txt", ":!b.txt"]), "a.txt");
}

/// The commit `old` has a directory at `f`, the present one a file. The files with their texts
/// and the index after `args`.
fn made_way(program: &str, args: &[&str]) -> [String; 3] {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    ok(root, &["init", "-q", "-b", "old", "."]);
    fs::create_dir(root.join("f")).unwrap();
    fs::write(root.join("f/x"), "x\n").unwrap();
    fs::write(root.join("f/y"), "y\n").unwrap();
    ok(root, &["add", "f/x", "f/y"]);
    ok(root, &["commit", "-q", "-m", "one"]);
    ok(root, &["checkout", "-q", "-b", "main"]);
    ok(root, &["rm", "-q", "-r", "f"]);
    fs::write(root.join("f"), "file\n").unwrap();
    ok(root, &["add", "f"]);
    ok(root, &["commit", "-q", "-m", "two"]);
    let out = run(program, root, args);
    assert!(out.status.success(), "{program}, {args:?}: {out:?}");
    let text = |name: &str| fs::read_to_string(root.join(name)).unwrap_or_default();
    let index = ok(root, &["ls-files", "-s"]);
    [text("f/x"), text("f/y"), index]
}

#[test]
fn the_name_of_a_file_brings_back_the_directory_of_the_source() {
    for args in [
        &["restore", "--source", "old", "f"][..],
        &["restore", "--source", "old", "-S", "-W", "f"],
        &["checkout", "--no-overlay", "old", "--", "f"],
        &["checkout", "old", "--", "f"],
        &["restore", "--source", "old", "f/x"],
    ] {
        let arks = made_way(ARKS, args);
        assert_eq!(arks[0], "x\n", "{args:?}");
        assert_eq!(arks[1].is_empty(), args.ends_with(&["f/x"]), "{args:?}");
        if Command::new("git").arg("version").output().is_ok() {
            assert_eq!(arks, made_way("git", args), "{args:?}");
        }
    }
}

#[test]
fn a_file_below_the_file_of_the_source_is_unknown() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    ok(root, &["init", "-q", "-b", "old", "."]);
    fs::write(root.join("f"), "file\n").unwrap();
    ok(root, &["add", "f"]);
    ok(root, &["commit", "-q", "-m", "one"]);
    ok(root, &["checkout", "-q", "-b", "main"]);
    ok(root, &["rm", "-q", "f"]);
    fs::create_dir(root.join("f")).unwrap();
    fs::write(root.join("f/x"), "x\n").unwrap();
    ok(root, &["add", "f/x"]);
    ok(root, &["commit", "-q", "-m", "two"]);
    fs::write(root.join("f/x"), "edited by hand\n").unwrap();
    for args in [
        &["restore", "--source", "old", "f", "f/x"][..],
        &["restore", "--source", "old", "-S", "-W", "f/x", "f"],
        &["checkout", "--no-overlay", "old", "--", "**/x", "."],
    ] {
        for program in [ARKS, "git"] {
            if program == "git" && Command::new("git").arg("version").output().is_err() {
                continue;
            }
            let out = run(program, root, args);
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(out.status.code(), Some(1), "{program}, {args:?}: {err}");
            assert!(
                err.contains("did not match any file(s) known to git"),
                "{err}"
            );
            let text = fs::read_to_string(root.join("f/x")).unwrap();
            assert_eq!(text, "edited by hand\n", "{program}, {args:?}");
        }
    }
}
