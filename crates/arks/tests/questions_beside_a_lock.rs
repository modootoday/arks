//! Commands that ask about each part of a change, beside `.git/index.lock` of another command.
//!
//! Git behaviour: git-add(1), git-stash(1), git-commit(1) (`--patch`), and git 2.56.1.
//! <https://git-scm.com/docs/git-add#Documentation/git-add.txt---patch>

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

fn command(dir: &Path, line: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .args(line.split_whitespace())
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid");
    command
}

fn ok(dir: &Path, line: &str) -> String {
    let out = command(dir, line).output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{line}: {error}");
    String::from_utf8(out.stdout).unwrap()
}

/// `a` and `b` are changed, and with `staged` the changes are in the index.
fn repository(staged: bool) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok(dir, "init -q -b main .");
    for text in ["old\n", "new\n"] {
        fs::write(dir.join("a"), text).unwrap();
        fs::write(dir.join("b"), text).unwrap();
        if text == "old\n" || staged {
            ok(dir, "add a b");
        }
        if text == "old\n" {
            ok(dir, "commit -q -m one");
        }
    }
    tmp
}

/// Entries of the index, the files, the stash and the last commit.
fn state(dir: &Path) -> [String; 4] {
    let files = ["a", "b"].map(|name| fs::read_to_string(dir.join(name)).unwrap());
    [
        ok(dir, "ls-files -s"),
        files.concat(),
        ok(dir, "stash list"),
        ok(dir, "log --format=%s"),
    ]
}

/// A command that waits for an answer.
struct Asking(Child);

impl Asking {
    fn start(dir: &Path, line: &str) -> Self {
        let mut child = command(dir, line).stdin(Stdio::piped()).spawn().unwrap();
        wait_for_question(&mut child);
        Self(child)
    }

    fn answer(&mut self, text: &str) {
        let input = self.0.stdin.as_mut().unwrap();
        input.write_all(text.as_bytes()).unwrap();
        input.flush().unwrap();
    }

    fn end(mut self) -> (Option<i32>, String) {
        drop(self.0.stdin.take());
        let out = self.0.wait_with_output().unwrap();
        let error = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code(), error)
    }
}

fn wait_for_question(child: &mut Child) {
    let (mut said, mut byte) = (Vec::new(), [0]);
    let output = child.stdout.as_mut().unwrap();
    while !said.ends_with(b"]? ") {
        let more = output.read(&mut byte).unwrap();
        assert_eq!(more, 1, "no question: {}", String::from_utf8_lossy(&said));
        said.push(byte[0]);
    }
}

fn run_with_answers(dir: &Path, line: &str) -> (Option<i32>, String) {
    let mut child = command(dir, line).stdin(Stdio::piped()).spawn().unwrap();
    // A command that refuses at once does not read the answers.
    let _ = child.stdin.take().unwrap().write_all(b"y\ny\ny\ny\n");
    let out = child.wait_with_output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code(), error)
}

/// Command, whether the changes are staged, and the status beside a lock. Without the word `push`
/// or `save` a stash ends with 1. The others leave each entry as it is, say so, and end with 0;
/// `checkout -p HEAD` has set the file back then, as in git.
const ROWS: &[(&str, bool, i32)] = &[
    ("stash -p", false, 1),
    ("stash -p -- a", false, 1),
    ("stash -p --keep-index", false, 1),
    ("stash push -p", false, 128),
    ("stash push -p -- a", false, 128),
    ("stash save -p", false, 128),
    ("commit -p -m two", false, 128),
    ("add -p", false, 0),
    ("reset -p", true, 0),
    ("restore -p --staged", true, 0),
    ("checkout -p HEAD", true, 0),
];

#[test]
fn nothing_changes_beside_a_lock() {
    for (line, staged, status) in ROWS {
        let tmp = repository(*staged);
        let dir = tmp.path();
        let mut before = state(dir);
        if *line == "checkout -p HEAD" {
            before[1] = "old\nold\n".into();
        }
        fs::write(dir.join(".git/index.lock"), "").unwrap();
        let (code, error) = run_with_answers(dir, line);
        assert_eq!(code, Some(*status), "{line}: {error}");
        let refusals = error.matches("index.lock': File exists").count();
        let expected = if *status == 0 { 2 } else { 1 };
        assert_eq!(refusals, expected, "{line}: {error}");
        fs::remove_file(dir.join(".git/index.lock")).unwrap();
        assert_eq!(state(dir), before, "{line}");
    }
}

#[test]
fn a_lock_that_comes_during_the_question_is_seen() {
    for (line, staged, status) in ROWS.iter().filter(|row| row.2 == 0) {
        let tmp = repository(*staged);
        let dir = tmp.path();
        let before = state(dir);
        let mut asking = Asking::start(dir, line);
        fs::write(dir.join(".git/index.lock"), "").unwrap();
        asking.answer("y\n");
        // The question about the second file comes after the first one was left out.
        wait_for_question(&mut asking.0);
        fs::remove_file(dir.join(".git/index.lock")).unwrap();
        asking.answer("y\n");
        let (code, error) = asking.end();
        assert_eq!(code, Some(*status), "{line}: {error}");
        assert_eq!(error.matches("index.lock': File exists").count(), 1);
        let after = state(dir);
        let entries =
            |state: &[String; 4]| -> Vec<String> { state[0].lines().map(str::to_owned).collect() };
        assert_eq!(entries(&after)[0], entries(&before)[0], "{line}: a");
        assert_ne!(entries(&after)[1], entries(&before)[1], "{line}: b");
        let files = if *line == "checkout -p HEAD" {
            "old\nold\n"
        } else {
            "new\nnew\n"
        };
        assert_eq!(after[1], files, "{line}");
    }
}

/// The entry of a stash needs no lock once the question is asked.
#[test]
fn stash_keeps_what_was_chosen_beside_a_later_lock() {
    let tmp = repository(false);
    let dir = tmp.path();
    let mut asking = Asking::start(dir, "stash -p");
    fs::write(dir.join(".git/index.lock"), "").unwrap();
    asking.answer("y\nn\n");
    let (code, error) = asking.end();
    assert_eq!(code, Some(0), "{error}");
    fs::remove_file(dir.join(".git/index.lock")).unwrap();
    assert_eq!(state(dir)[1], "old\nnew\n");
    ok(dir, "checkout -q -- b");
    ok(dir, "stash pop -q");
    assert_eq!(state(dir)[1], "new\nold\n");
}

/// `commit -p` holds the lock while it asks: what another command would stage meanwhile does not
/// come into the commit.
#[test]
fn commit_holds_the_lock_while_it_asks() {
    let tmp = repository(false);
    let dir = tmp.path();
    let mut asking = Asking::start(dir, "commit -q -p -m two");
    let other = command(dir, "add b").output().unwrap();
    assert_eq!(other.status.code(), Some(128));
    asking.answer("y\nn\n");
    let (code, error) = asking.end();
    assert_eq!(code, Some(0), "{error}");
    assert!(!dir.join(".git/index.lock").exists());
    assert_eq!(ok(dir, "diff --name-only HEAD~1 HEAD"), "a\n");
    assert_eq!(ok(dir, "diff --name-only"), "b\n");
}
