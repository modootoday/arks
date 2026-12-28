//! `<a>...<b>` with a side that is a tree or a blob, or a tag of one, is an error.
//!
//! Cite: <https://git-scm.com/docs/gitrevisions> (`<rev1>...<rev2>`). Every row was measured
//! with git 2.43.0 and 2.56.1.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Exit status, standard output and standard error.
fn arks(dir: &Path, args: &[&str], input: &str) -> (Option<i32>, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com")
            .env(format!("GIT_{who}_DATE"), "1000000000 +0000");
    }
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // A command that reads nothing may have ended already.
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let (code, out, errors) = arks(dir, args, "");
    assert_eq!(code, Some(0), "{args:?}: {errors}");
    out
}

/// `main` is one commit after `b`; `tree` and `blob` are tags of what the names say, `commit` is
/// a tag of `main`.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    ok(at, &["init", "-q", "-b", "main"]);
    for text in ["1\n", "2\n"] {
        fs::write(at.join("f"), text).unwrap();
        ok(at, &["add", "f"]);
        ok(at, &["commit", "-qm", text.trim_end()]);
    }
    ok(at, &["branch", "b", "main~1"]);
    for (name, of) in [
        ("tree", "main^{tree}"),
        ("blob", "main:f"),
        ("commit", "main"),
    ] {
        ok(at, &["tag", "-a", "-m", "t", name, of]);
    }
    dir
}

const SIDES: [(&str, &str); 4] = [
    ("main^{tree}", "tree"),
    ("main:f", "blob"),
    ("tree", ""),
    ("blob", ""),
];

/// The range, and the lines about its sides; none where the two gits name different objects.
fn ranges(at: &Path) -> Vec<(String, Option<String>)> {
    let mut ranges = Vec::new();
    for (side, kind) in SIDES {
        let id = ok(at, &["rev-parse", side]);
        let line = format!(
            "error: object {} is a {kind}, not a commit\n",
            id.trim_end()
        );
        let line = (!kind.is_empty()).then_some(line);
        ranges.push((format!("{side}...b"), line.clone()));
        ranges.push((format!("b...{side}"), line.clone()));
        ranges.push((format!("{side}...{side}"), line.map(|line| line.repeat(2))));
    }
    ranges
}

fn is_refused(got: &(Option<i32>, String, String), lines: &Option<String>, last: &str, row: &str) {
    let (code, _, errors) = got;
    assert_eq!(*code, Some(128), "{row}: {got:?}");
    match lines {
        Some(lines) => assert_eq!(*errors, format!("{lines}{last}"), "{row}"),
        None => assert!(errors.ends_with(last), "{row}: {errors}"),
    }
}

#[test]
fn the_walks_and_diff_refuse_a_side_that_is_no_commit() {
    let dir = repository();
    for (range, lines) in ranges(dir.path()) {
        let last = format!("fatal: Invalid symmetric difference expression {range}\n");
        for command in ["rev-list", "log", "show", "shortlog", "diff"] {
            let got = arks(dir.path(), &[command, &range], "");
            is_refused(&got, &lines, &last, &format!("{command} {range}"));
            assert_eq!(got.1, "", "{command} {range}");
        }
        let got = arks(dir.path(), &["rev-list", "--not", &range], "");
        is_refused(&got, &lines, &last, &format!("rev-list --not {range}"));
        let got = arks(dir.path(), &["rev-list", "--stdin"], &format!("{range}\n"));
        is_refused(&got, &lines, &last, &format!("rev-list --stdin {range}"));

        let got = arks(dir.path(), &["rev-list", "--ignore-missing", &range], "");
        assert_eq!((got.0, got.1.as_str()), (Some(0), ""), "{range}");
    }
}

#[test]
fn rev_parse_refuses_a_side_that_is_no_commit() {
    let dir = repository();
    for (range, lines) in ranges(dir.path()) {
        let last = format!(
            "fatal: ambiguous argument '{range}': unknown revision or path not in the working \
             tree.\nUse '--' to separate paths from revisions, like this:\n\
             'git <command> [<revision>...] -- [<file>...]'\n"
        );
        // With a path in a side the last line is about the name before the colon or the path.
        let (lines, last) = match range.contains(':') {
            true => (None, "\n"),
            false => (lines, last.as_str()),
        };
        let got = arks(dir.path(), &["rev-parse", &range], "");
        is_refused(&got, &lines, last, &format!("rev-parse {range}"));
        let (left, right) = range.split_once("...").unwrap();
        let mut want = ok(dir.path(), &["rev-parse", right]);
        want += &ok(dir.path(), &["rev-parse", left]);
        assert_eq!(got.1, want + &range + "\n");
    }
}

#[test]
fn two_dots_and_a_tag_of_a_commit_stay_right() {
    let dir = repository();
    let b = ok(dir.path(), &["rev-parse", "b"]);
    for (side, _) in SIDES {
        let range = format!("{side}..b");
        assert_eq!(ok(dir.path(), &["rev-list", &range]), b, "{range}");
        let range = format!("b..{side}");
        assert_eq!(ok(dir.path(), &["rev-list", &range]), "", "{range}");
    }
    let main = ok(dir.path(), &["rev-parse", "main"]);
    assert_eq!(ok(dir.path(), &["rev-list", "commit...b"]), main);
    let tag = ok(dir.path(), &["rev-parse", "commit"]);
    let want = format!("{b}{tag}^{b}");
    assert_eq!(ok(dir.path(), &["rev-parse", "commit...b"]), want);
    let got = ok(dir.path(), &["diff", "--name-only", "b...commit"]);
    assert_eq!(got, "f\n");
}
