//! `%x` with two hexadecimal digits in a format is the byte with that value.
//!
//! Cite: <https://git-scm.com/docs/pretty-formats>. Every row was measured with git 2.43.0
//! and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

fn bytes(dir: &Path, args: &[&str]) -> Vec<u8> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com")
            .env(format!("GIT_{who}_DATE"), "1000000000 +0000");
    }
    let out = command.output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {errors}");
    out.stdout
}

/// Two commits, `one` and `two`, that write the file `f`.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    bytes(at, &["init", "-q", "-b", "main"]);
    for name in ["one", "two"] {
        fs::write(at.join("f"), name).unwrap();
        bytes(at, &["add", "f"]);
        bytes(at, &["commit", "-q", "-m", name, "-m", "body"]);
    }
    dir
}

#[track_caller]
fn check(dir: &Path, args: &[&str], want: &[u8]) {
    let got = bytes(dir, args);
    let (got, want) = (got.escape_ascii(), want.escape_ascii());
    assert_eq!(got.to_string(), want.to_string(), "{args:?}");
}

#[test]
fn two_digits_are_one_byte() {
    let dir = repository();
    for (format, want) in [
        ("%s%x09%an", &b"two\tA\n"[..]),
        ("%x41%x0a%s", b"A\ntwo\n"),
        ("%x00z%x00", b"\0z\0\n"),
        ("%xE2%x82%xac", b"\xe2\x82\xac\n"),
        ("%xff", b"\xff\n"),
        ("%xfF%s", b"\xfftwo\n"),
        ("%xc3%s%xa9", b"\xc3two\xa9\n"),
        ("%x", b"%x\n"),
        ("%x4", b"%x4\n"),
        ("%xZ1|%x4g|%xX41", b"%xZ1|%x4g|%xX41\n"),
        ("%x%x41", b"%xA\n"),
        ("%%x41", b"%x41\n"),
    ] {
        let format = format!("--format={format}");
        check(dir.path(), &["log", "-1", &format], want);
        check(dir.path(), &["show", "-s", &format], want);
        let id = bytes(dir.path(), &["rev-parse", "HEAD"]);
        let with_id = [b"commit ", &id[..], want].concat();
        check(dir.path(), &["rev-list", "-1", &format, "HEAD"], &with_id);
    }
}

#[test]
fn the_bytes_stay_beside_a_graph_and_a_diff() {
    let dir = repository();
    let at = dir.path();
    let graph = ["log", "--graph", "--format=%xff%s"];
    check(at, &graph, b"* \xfftwo\n* \xffone\n");
    let names = ["log", "-1", "--name-only", "--format=%xc3%s"];
    check(at, &names, b"\xc3two\n\nf\n");
    let tree = ["diff-tree", "--name-only", "--format=%xff%s", "HEAD"];
    check(at, &tree, b"\xfftwo\n\nf\n");
}

#[test]
fn shortlog_makes_one_line_of_what_a_format_gives() {
    let dir = repository();
    for (format, want) in [
        ("%xff%s", &b"\xffone\n      \xfftwo"[..]),
        ("%xc3%xa9", b"\xc3\xa9\n      \xc3\xa9"),
        ("%x20%s%x09", b"one\n      two"),
        ("%n%s%x0d%x0a%b", b"one body\n      two body"),
        ("%s%n%n%b", b"one\n      two"),
        ("%s%x00%an", b"one\n      two"),
    ] {
        let want = [b"A (2):\n      ", want, b"\n\n"].concat();
        let format = format!("--format={format}");
        check(dir.path(), &["shortlog", &format, "HEAD"], &want);
    }
    let group = ["shortlog", "-s", "--group=format:%xff%s%x00%an", "HEAD"];
    check(dir.path(), &group, b"     1\t\xffone\n     1\t\xfftwo\n");
}
