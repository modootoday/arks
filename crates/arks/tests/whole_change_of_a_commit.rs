//! What the change of a commit is when commits are compared: the mode and the content of a binary
//! file belong to it (git-cherry(1), git-patch-id(1)). Each history runs with git and with arks.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    command.args(args).current_dir(root);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "Change Tester");
        command.env(format!("GIT_{role}_EMAIL"), "change@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn")
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = run("git", root, args);
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {why}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// One step of a history.
enum Step {
    /// Write a file and commit.
    Write(&'static str, &'static [u8]),
    /// Give a file a mode with `update-index --chmod` and commit.
    Mode(&'static str, &'static str),
    /// Both in one commit.
    WriteMode(&'static str, &'static [u8], &'static str),
    /// A commit without a change.
    Nothing,
}
use Step::{Mode, Nothing, Write, WriteMode};

const FIRST: &[u8] = b"\0first";
const SECOND: &[u8] = b"\0second";
const THIRD: &[u8] = b"\0third";

fn add(root: &Path, name: &str, mode: Option<&str>) {
    git(root, &["add", name]);
    if let Some(mode) = mode {
        git(root, &["update-index", &format!("--chmod={mode}"), name]);
    }
}

/// Commit `steps` on `branch`, with the subjects `<branch>-1`, `<branch>-2` and so on.
fn commit(root: &Path, branch: &str, steps: &[Step]) {
    git(root, &["checkout", "-q", "-f", branch]);
    for (n, step) in steps.iter().enumerate() {
        match step {
            Write(name, bytes) => {
                fs::write(root.join(name), bytes).unwrap();
                add(root, name, None);
            }
            Mode(name, mode) => add(root, name, Some(mode)),
            WriteMode(name, bytes, mode) => {
                fs::write(root.join(name), bytes).unwrap();
                add(root, name, Some(mode));
            }
            Nothing => {}
        }
        let subject = format!("{branch}-{}", n + 1);
        git(root, &["commit", "-q", "--allow-empty", "-m", &subject]);
        // The file on the disk gets the mode that is recorded.
        git(root, &["reset", "-q", "--hard"]);
    }
}

/// `topic` and `upstream` on one base with a binary file and two text files.
fn history(dir: &TempDir, name: &str, upstream: &[Step], topic: &[Step]) -> PathBuf {
    let root = dir.path().join(name);
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "topic"]);
    for (file, bytes) in [("bin", FIRST), ("one", b"1\n2\n3\n"), ("two", b"2\n")] {
        fs::write(root.join(file), bytes).unwrap();
    }
    git(&root, &["add", "bin", "one", "two"]);
    git(&root, &["commit", "-q", "-m", "base"]);
    git(&root, &["branch", "upstream"]);
    commit(&root, "upstream", upstream);
    commit(&root, "topic", topic);
    root
}

/// Histories for the commands that only read: upstream, topic.
fn pairs_of_changes() -> Vec<(&'static str, Vec<Step>, Vec<Step>)> {
    vec![
        (
            "other",
            vec![Write("bin", SECOND)],
            vec![Write("bin", THIRD)],
        ),
        (
            "same",
            vec![Write("bin", SECOND)],
            vec![Write("bin", SECOND)],
        ),
        (
            "mode",
            vec![Write("bin", SECOND)],
            vec![WriteMode("bin", SECOND, "+x")],
        ),
        ("modes", vec![Mode("bin", "+x")], vec![Mode("one", "+x")]),
        ("added", vec![Write("n", SECOND)], vec![Write("n", THIRD)]),
        ("empty", vec![Nothing], vec![Nothing]),
        ("none", vec![Nothing], vec![Mode("one", "+x")]),
        (
            "spaces",
            vec![Write("two", b"a b\n")],
            vec![Write("two", b"ab\n")],
        ),
        (
            "two",
            vec![Write("bin", SECOND), Write("two", b"3\n")],
            vec![Write("two", b"3\n"), Write("bin", THIRD)],
        ),
    ]
}

#[test]
fn cherry_and_cherry_pick_compare_the_whole_change() {
    let dir = TempDir::new().unwrap();
    for (name, upstream, topic) in pairs_of_changes() {
        let root = history(&dir, name, &upstream, &topic);
        for args in [
            &["cherry", "upstream", "topic"][..],
            &["cherry", "-v", "topic", "upstream"],
            &["log", "--format=%s", "--cherry-pick", "upstream...topic"],
            &[
                "rev-list",
                "--cherry-pick",
                "--right-only",
                "upstream...topic",
            ],
            &[
                "rev-list",
                "--cherry-mark",
                "--right-only",
                "upstream...topic",
            ],
            &["rev-list", "--count", "--cherry-pick", "upstream...topic"],
        ] {
            let ours = run(ARKS, &root, args);
            assert!(ours.status.success(), "{name} {args:?}");
            let ours = String::from_utf8_lossy(&ours.stdout).into_owned();
            assert_eq!(ours, git(&root, args), "{name} {args:?}");
        }
    }
}

fn patch_id(program: &str, root: &Path, form: &str, patch: &Path) -> String {
    let out = Command::new(program)
        .args(["patch-id", form])
        .current_dir(root)
        .env("ARKS_PERSONALITY", "git")
        .stdin(fs::File::open(patch).unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {form}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn patch_id_counts_the_names_of_a_binary_file() {
    let dir = TempDir::new().unwrap();
    let steps = [
        Write("bin", SECOND),
        Mode("bin", "+x"),
        WriteMode("bin", THIRD, "-x"),
        Write("new", SECOND),
        Write("one", b"1\n"),
        Write("one", SECOND),
        Write("one", b"text\n"),
    ];
    let root = history(&dir, "r", &[], &steps);
    // Several files in one patch, binary ones first, between and last.
    for (name, bytes) in [
        ("a", SECOND),
        ("b", b"b\n".as_slice()),
        ("bin", SECOND),
        ("new", THIRD),
        ("one", b"1\n2\n"),
        ("z", FIRST),
    ] {
        fs::write(root.join(name), bytes).unwrap();
        git(&root, &["add", name]);
    }
    git(&root, &["commit", "-q", "-m", "several"]);
    fs::remove_file(root.join("a")).unwrap();
    fs::write(root.join("two"), "end\n").unwrap();
    git(&root, &["commit", "-q", "-a", "-m", "text last"]);
    for diff in [&["-p"][..], &["-p", "--binary"], &["-p", "--full-index"]] {
        let mut args = vec!["log", "--format=commit %H"];
        args.extend(diff);
        let patch = dir.path().join("patch");
        fs::write(&patch, run("git", &root, &args).stdout).unwrap();
        for form in ["--stable", "--unstable", "--verbatim"] {
            let theirs = patch_id("git", &root, form, &patch);
            assert_eq!(theirs.lines().count(), steps.len() + 3, "{diff:?}");
            let ours = patch_id(ARKS, &root, form, &patch);
            assert_eq!(ours, theirs, "{diff:?} {form}");
        }
    }
}
