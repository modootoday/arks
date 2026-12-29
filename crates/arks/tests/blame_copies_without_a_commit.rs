//! `blame -C` for lines without a commit: the files of the last commit in which it looks.
//!
//! Cite: <https://git-scm.com/docs/git-blame> (`-C`: "from other files that were modified in the
//! same commit"). Which files count as modified is measured with git 2.43.0 and 2.56.1: those
//! that the index holds with another content, or no longer.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const LINES: &str = "the first line is long enough to be found as a copy\n\
the second line is long enough to be found as a copy\n";

fn out(dir: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// A commit with the lines in `source`, which now stand in `other` or `new` too.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    out(top, &["init", "-q", "-b", "main"]);
    out(top, &["config", "core.autocrlf", "false"]);
    fs::write(top.join("source"), LINES).unwrap();
    fs::write(top.join("other"), "other\n").unwrap();
    out(top, &["add", "."]);
    out(top, &["commit", "-qm", "one"]);
    fs::write(top.join("other"), LINES).unwrap();
    fs::write(top.join("new"), LINES).unwrap();
    out(top, &["add", "new"]);
    dir
}

/// Whether `blame` finds the lines of `file` in `source`.
fn is_found(top: &Path, file: &str, options: &[&str]) -> bool {
    let args = [&["blame", "-s", "-f"], options, &[file]].concat();
    let shown = out(top, &args);
    let found = shown.lines().filter(|line| line.contains(" source "));
    let count = found.count();
    assert!(count == 0 || count == 2, "{args:?}: {shown}");
    count == 2
}

#[test]
fn a_file_counts_as_changed_when_the_index_has_changed() {
    let dir = repository();
    let top = dir.path();
    for options in [&["-C"][..], &["-C", "-C"]] {
        assert!(!is_found(top, "other", options), "{options:?}");
    }
    assert!(is_found(top, "other", &["-C", "-C", "-C"]));

    // An edit that is not staged does not count.
    fs::write(top.join("source"), format!("{LINES}more\n")).unwrap();
    assert!(!is_found(top, "other", &["-C"]));
    out(top, &["add", "source"]);
    assert!(is_found(top, "other", &["-C"]));

    // A file that the index no longer holds does.
    fs::write(top.join("source"), LINES).unwrap();
    out(top, &["add", "source"]);
    assert!(!is_found(top, "other", &["-C"]));
    out(top, &["rm", "-q", "--cached", "source"]);
    assert!(is_found(top, "other", &["-C"]));
}

#[test]
fn a_new_file_is_looked_for_in_all_files_with_two_options() {
    let dir = repository();
    let top = dir.path();
    assert!(!is_found(top, "new", &["-C"]));
    assert!(is_found(top, "new", &["-C", "-C"]));
}
