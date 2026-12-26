//! The people in a `fast-import` stream (#1651), compared with git.
//! Cite: <https://git-scm.com/docs/git-fast-import> (`author`, `committer`, `tagger`, date formats).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const FINE: &str = "A <a@example.com> 1700000000 +0000";

fn run(program: &str, dir: &Path, args: &[&str], stdin: &str) -> (Option<i32>, String) {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        // For the reflog (#1590).
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // A refused import can end before it has read everything.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

/// The exit code of the import, and the commit and the tag that it made.
fn result(program: &str, options: &[&str], stream: &str) -> [(Option<i32>, String); 3] {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    run("git", dir, &["init", "-q", "-b", "main"], "");
    let args = [&["fast-import", "--quiet"], options].concat();
    let import = run(program, dir, &args, stream);
    let show = |name: &str| run("git", dir, &["cat-file", "-p", name], "");
    [import, show("refs/heads/main"), show("refs/tags/t")]
}

fn both(options: &[&str], stream: &str) -> [(Option<i32>, String); 3] {
    let as_git = result("git", options, stream);
    let ours = result(ARKS, options, stream);
    assert_eq!(ours, as_git, "{options:?}\n{stream}");
    as_git
}

fn commit(people: &str) -> String {
    format!("commit refs/heads/main\n{people}data 3\nmsg\n")
}

#[test]
fn a_person_without_a_name_is_kept() {
    for who in [
        " <a@b> 1700000000 +0900",
        "<a@b> 5 +0000",
        "A  B <> 5 -0330",
        "A <a b> 0 +0000",
    ] {
        let people = format!("author {who}\ncommitter {FINE}\n");
        let [import, made, _] = both(&[], &commit(&people));
        assert_eq!(import.0, Some(0), "{who}");
        assert!(made.1.contains(" 1700000000 +0000\n"), "{who}");
        both(&[], &commit(&format!("committer {who}\n")));
        let tag = format!("tag t\nfrom refs/heads/main\ntagger {who}\ndata 2\nt\n");
        both(&[], &(commit(&format!("committer {FINE}\n")) + &tag));
    }
}

#[test]
fn a_line_that_cannot_be_read_ends_the_import() {
    for who in [
        "M a@b 5 +0000",
        "M <a@b 5 +0000",
        "M<a@b> 5 +0000",
        "M <a@b>5 +0000",
        "M <a@b>",
        "M <a@b> ",
        "M <a@b> 5",
        "M <a@b> x +0000",
        "M <a@b> 5 0000",
        "M <a@b> now",
    ] {
        let people = format!("author {who}\ncommitter {FINE}\n");
        let [import, made, _] = both(&[], &commit(&people));
        assert_eq!((import.0, made.0), (Some(128), Some(128)), "{who}");
        let tag = format!("tag t\nfrom refs/heads/main\ntagger {who}\ndata 2\nt\n");
        both(&[], &(commit(&format!("committer {FINE}\n")) + &tag));
    }
    both(&[], &commit(""));
    both(&[], &commit(&format!("author {FINE}\n")));
}

#[test]
fn the_other_date_formats_are_read() {
    let rfc = commit("committer A <a@b> Tue, 14 Nov 2023 22:13:20 +0100\n");
    both(&["--date-format=rfc2822"], &rfc);
    both(&[], &format!("feature date-format=rfc2822\n{rfc}"));
    both(
        &["--date-format=rfc2822"],
        &commit("committer A <a@b> nonsense\n"),
    );
    both(
        &["--date-format=raw-permissive"],
        &commit(&format!("committer {FINE}\n")),
    );
    both(
        &["--date-format=none"],
        &commit(&format!("committer {FINE}\n")),
    );
    both(
        &["--date-format=now"],
        &commit(&format!("committer {FINE}\n")),
    );
    let now = result(
        ARKS,
        &["--date-format=now"],
        &commit("committer A <a@b> now\n"),
    );
    assert_eq!((now[0].0, now[1].0), (Some(0), Some(0)));
    assert!(!now[1].1.contains("<a@b> 0 "), "{}", now[1].1);
}

#[test]
fn a_repository_goes_through_a_stream_unchanged() {
    let dir = TempDir::new().unwrap();
    let git = |args: &[&str], stdin: &str| run("git", dir.path(), args, stdin).1;
    git(&["init", "-q", "-b", "main"], "");
    let stream = commit("author  <a@b> 1700000000 +0900\ncommitter  <a@b> 1700000001 +0900\n");
    git(&["fast-import", "--quiet"], &stream);
    let full = git(&["fast-export", "main"], "");
    let made = git(&["cat-file", "-p", "main"], "");
    assert_eq!(both(&[], &full)[1].1, made);
}
