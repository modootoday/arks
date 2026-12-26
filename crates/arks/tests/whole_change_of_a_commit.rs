//! What a rebase leaves out: only commits whose whole change upstream has already. A change of
//! the mode and the content of a binary file belong to the change (git-rebase(1), git-cherry(1),
//! git-patch-id(1)). Each history runs with git and with arks and has to end the same.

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

/// The subjects from the newest on, and the files of HEAD with their modes.
fn result(root: &Path) -> (String, String) {
    (
        git(root, &["log", "--format=%s"]).replace('\n', " "),
        git(root, &["ls-tree", "-r", "HEAD"]),
    )
}

/// Run `args` with git and with arks. Both have to end with the subjects `want` and the same
/// files.
fn same(args: &[&str], upstream: &[Step], topic: &[Step], want: &str) {
    let dir = TempDir::new().unwrap();
    let mut files = Vec::new();
    for (name, program) in [("git", "git"), ("arks", ARKS)] {
        let root = history(&dir, name, upstream, topic);
        let out = run(program, &root, args);
        let why = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{name} {args:?}: {why}");
        let (subjects, tree) = result(&root);
        assert_eq!(subjects.trim_end(), want, "{name} {args:?}: {why}");
        assert_eq!(git(&root, &["status", "--porcelain"]), "", "{name}");
        files.push(tree);
    }
    assert_eq!(files[0], files[1], "{args:?}");
}

const FORMS: [&[&str]; 5] = [
    &["rebase", "upstream"],
    &["rebase", "--apply", "upstream"],
    &["rebase", "-i", "upstream"],
    &["rebase", "--no-reapply-cherry-picks", "upstream"],
    &["rebase", "--reapply-cherry-picks", "upstream"],
];

#[test]
fn a_mode_change_is_kept_beside_one_of_another_file() {
    for form in FORMS {
        let want = "topic-1 upstream-1 base";
        same(form, &[Mode("two", "+x")], &[Mode("one", "+x")], want);
    }
}

#[test]
fn a_mode_change_is_kept_beside_a_commit_without_a_change() {
    for form in FORMS {
        let want = "topic-1 upstream-1 base";
        same(form, &[Nothing], &[Mode("one", "+x")], want);
    }
}

#[test]
fn a_commit_without_a_change_is_kept_beside_another_one() {
    for form in FORMS {
        // Measured: with `--apply` two commits without a change are the same change.
        let want = match form[1] {
            "--apply" => "topic-2 upstream-1 base",
            _ => "topic-2 topic-1 upstream-1 base",
        };
        same(form, &[Nothing], &[Nothing, Mode("one", "+x")], want);
    }
}

#[test]
fn a_mode_change_with_an_edit_that_upstream_has_is_kept() {
    let edit = b"1\n2\n3\n4\n";
    for form in FORMS {
        same(
            form,
            &[Write("one", edit)],
            &[WriteMode("one", edit, "+x")],
            "topic-1 upstream-1 base",
        );
        // Upstream has taken the edit back.
        same(
            form,
            &[Write("one", edit), Write("one", b"1\n2\n3\n")],
            &[WriteMode("one", edit, "+x")],
            "topic-1 upstream-2 upstream-1 base",
        );
        same(
            form,
            &[Write("bin", SECOND)],
            &[WriteMode("bin", SECOND, "+x")],
            "topic-1 upstream-1 base",
        );
    }
}

#[test]
fn another_change_of_a_binary_file_is_kept() {
    for form in FORMS {
        same(
            form,
            &[Write("bin", SECOND), Write("bin", FIRST)],
            &[Write("bin", THIRD)],
            "topic-1 upstream-2 upstream-1 base",
        );
    }
}

#[test]
fn a_change_that_upstream_has_is_left_out() {
    let left_out = "topic-2 upstream-2 upstream-1 base";
    let new = || Write("new", b"n\n");
    for form in &FORMS[..4] {
        let there = [Write("two", b"u\n"), Write("bin", SECOND)];
        same(form, &there, &[Write("bin", SECOND), new()], left_out);
        let there = [Write("two", b"u\n"), Mode("one", "+x")];
        same(form, &there, &[Mode("one", "+x"), new()], left_out);
    }
}

#[test]
fn an_edit_that_upstream_has_in_another_state_of_the_file_is_left_out() {
    // The files differ in a line far from the edit: the change is the same, the contents are not.
    let far = b"0\n2\n3\n4\n5\n6\n7\n8\n9\n";
    let both = b"0\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
    let near = b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
    let start = b"1\n2\n3\n4\n5\n6\n7\n8\n9\n";
    let dir = TempDir::new().unwrap();
    for (name, program) in [("git", "git"), ("arks", ARKS)] {
        let root = history(&dir, name, &[], &[Write("one", start)]);
        git(&root, &["branch", "-f", "upstream", "topic"]);
        commit(&root, "upstream", &[Write("one", far), Write("one", both)]);
        git(&root, &["checkout", "-q", "topic"]);
        fs::write(root.join("one"), near).unwrap();
        git(&root, &["commit", "-q", "-a", "-m", "last"]);
        let out = run(program, &root, &["rebase", "upstream"]);
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{name}: {said}");
        assert!(
            said.contains("skipped previously applied commit"),
            "{name}: {said}"
        );
        assert_eq!(
            git(&root, &["rev-parse", "HEAD"]),
            git(&root, &["rev-parse", "upstream"]),
            "{name}"
        );
    }
}

#[test]
fn keep_base_keeps_what_upstream_has() {
    for form in [
        &["rebase", "--keep-base", "upstream"][..],
        &[
            "rebase",
            "--keep-base",
            "--no-reapply-cherry-picks",
            "upstream",
        ],
        &[
            "rebase",
            "--keep-base",
            "--reapply-cherry-picks",
            "upstream",
        ],
    ] {
        same(
            form,
            &[Write("two", b"u\n"), Write("one", b"new\n")],
            &[Write("one", b"new\n"), Mode("two", "+x")],
            "topic-2 topic-1 base",
        );
        // Upstream has taken the edit back: with the commit its content would be gone.
        same(
            form,
            &[Write("one", b"new\n"), Write("one", b"1\n2\n3\n")],
            &[WriteMode("one", b"new\n", "+x")],
            "topic-1 base",
        );
    }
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

#[test]
fn format_patch_leaves_out_what_upstream_has() {
    let dir = TempDir::new().unwrap();
    for (name, upstream, topic) in pairs_of_changes() {
        let root = history(&dir, name, &upstream, &topic);
        let subjects = |program: &str| -> Vec<String> {
            let args = [
                "format-patch",
                "--stdout",
                "--ignore-if-in-upstream",
                "upstream..topic",
            ];
            let out = run(program, &root, &args);
            assert!(out.status.success(), "{name} {program}");
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|line| line.starts_with("Subject: "))
                .map(str::to_string)
                .collect()
        };
        assert_eq!(subjects(ARKS), subjects("git"), "{name}");
    }
}

#[test]
fn patch_id_has_the_hash_of_the_repository() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir(&root).unwrap();
    git(
        &root,
        &["init", "-q", "-b", "main", "--object-format=sha256"],
    );
    for (name, bytes) in [("one", b"1\n".as_slice()), ("one", b"2\n"), ("bin", FIRST)] {
        fs::write(root.join(name), bytes).unwrap();
        git(&root, &["add", name]);
        git(&root, &["commit", "-q", "-m", name]);
    }
    let patch = dir.path().join("patch");
    fs::write(&patch, run("git", &root, &["log", "-p"]).stdout).unwrap();
    let text_alone = dir.path().join("alone");
    fs::write(&text_alone, run("git", &root, &["diff", "HEAD~2"]).stdout).unwrap();
    for form in ["--stable", "--unstable"] {
        for (input, count) in [(&patch, 3), (&text_alone, 1)] {
            // Outside of a repository the ids have the length of SHA-1.
            for place in [root.as_path(), dir.path()] {
                let theirs = patch_id("git", place, form, input);
                assert_eq!(theirs.lines().count(), count);
                assert_eq!(patch_id(ARKS, place, form, input), theirs, "{form}");
            }
        }
    }
    let args = [
        "format-patch",
        "--stdout",
        "-1",
        "--base=HEAD~2",
        "--signature=x",
    ];
    let ids = |program: &str| -> Vec<String> {
        String::from_utf8_lossy(&run(program, &root, &args).stdout)
            .lines()
            .filter(|line| line.contains("patch-id"))
            .map(str::to_string)
            .collect()
    };
    assert_eq!(ids("git").len(), 1);
    assert_eq!(ids(ARKS), ids("git"));
}
