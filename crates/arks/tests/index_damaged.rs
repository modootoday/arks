//! An index that is not whole: what a command can still use of it, and what makes a new one.
//!
//! Formats: <https://git-scm.com/docs/gitformat-index>. Behaviour: git 2.56.1, but for the rows
//! that say otherwise.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(dir: &Path, line: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(line.split_whitespace())
        .stdin(Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap()
}

fn ok(dir: &Path, line: &str) -> String {
    let out = run(dir, line);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{line}: {error}");
    String::from_utf8(out.stdout).unwrap()
}

/// Two commits of `a` and `b`, and `a` is edited. The names have the same length, so each of the
/// two entries takes the same room.
fn repository(dir: &Path) {
    ok(dir, "init -q -b main");
    for (key, value) in [("maintenance.auto", "false"), ("core.autocrlf", "false")] {
        ok(dir, &format!("config {key} {value}"));
    }
    for text in ["1", "2"] {
        for name in ["a", "b"] {
            fs::write(dir.join(name), format!("{name}{text}")).unwrap();
        }
        ok(dir, "add a b");
        ok(dir, &format!("commit -q -m {text}"));
    }
    fs::write(dir.join("a"), "edit").unwrap();
}

/// Where the two entries of [`repository`] end: 12 bytes, and 64 for each.
const ENTRIES: usize = 12 + 2 * 64;

/// `good` with other bytes behind its entries.
fn behind_the_entries(good: &[u8], bytes: &[u8]) -> Vec<u8> {
    [&good[..ENTRIES], bytes].concat()
}

/// `good` with another number of entries.
fn count(good: &[u8], count: u32) -> Vec<u8> {
    let mut bytes = good.to_vec();
    bytes[8..12].copy_from_slice(&count.to_be_bytes());
    bytes
}

/// `good` in version 3, and its first entry has these extended flags.
fn extended_flags(good: &[u8], flags: u16) -> Vec<u8> {
    let mut bytes = good[..12 + 62].to_vec();
    bytes[7] = 3;
    bytes[12 + 60] |= 0x40;
    bytes.extend(flags.to_be_bytes());
    bytes.extend(b"a\0\0\0\0\0\0\0");
    [&bytes, &good[12 + 64..]].concat()
}

#[test]
fn what_is_broken_behind_the_entries_is_left_out() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir);
    let index = dir.join(".git/index");
    let good = fs::read(&index).unwrap();
    let kinds = [
        good[..good.len() - 1].to_vec(),
        good[..good.len() - 20].to_vec(),
        good[..good.len() - 30].to_vec(),
        good[..ENTRIES].to_vec(),
        good[..ENTRIES + 19].to_vec(),
        behind_the_entries(&good, &[b'x'; 27]),
        behind_the_entries(&good, &[&b"TREE\0\0\x27\x0f"[..], &[0; 40]].concat()),
        behind_the_entries(&good, &[&b"TREE\xff\xff\xff\xff"[..], &[0; 40]].concat()),
    ];
    for (n, kind) in kinds.iter().enumerate() {
        for (line, expected) in [
            ("status --porcelain", " M a\n"),
            ("ls-files", "a\nb\n"),
            ("add a", ""),
            ("reset -q --hard", ""),
        ] {
            fs::write(dir.join("a"), "edit").unwrap();
            fs::write(&index, kind).unwrap();
            assert_eq!(ok(dir, line), expected, "{line}, {n}");
            assert_eq!(ok(dir, "ls-files"), "a\nb\n", "{line}, {n}");
        }
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"a2");
    }
}

/// What puts a whole tree in the place of the index makes a new one.
#[test]
fn a_new_index_takes_the_place_of_one_with_cut_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir);
    let index = dir.join(".git/index");
    let entries = ok(dir, "ls-files -s");
    let good = fs::read(&index).unwrap();
    for (n, kind) in [good[..40].to_vec(), good[..80].to_vec()]
        .iter()
        .enumerate()
    {
        for (line, a) in [
            ("reset -q", "edit"),
            ("reset -q --hard", "a2"),
            ("checkout -q -f", "a2"),
            ("checkout -q -f main", "a2"),
            ("switch -q -f main", "a2"),
            ("read-tree --reset HEAD", "edit"),
            ("read-tree --reset -u HEAD", "a2"),
        ] {
            fs::write(dir.join("a"), "edit").unwrap();
            fs::write(&index, kind).unwrap();
            ok(dir, line);
            assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), a, "{line}, {n}");
            assert_eq!(ok(dir, "ls-files -s"), entries, "{line}, {n}");
        }
    }
}

/// `reset --soft` does not need the entries.
#[test]
fn a_soft_reset_leaves_cut_entries_as_they_are() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir);
    let index = dir.join(".git/index");
    let parent = ok(dir, "rev-parse HEAD~1");
    let cut = fs::read(&index).unwrap()[..80].to_vec();
    fs::write(&index, &cut).unwrap();
    ok(dir, "reset -q --soft HEAD~1");
    assert_eq!(ok(dir, "rev-parse HEAD"), parent);
    assert_eq!(fs::read(&index).unwrap(), cut);
}

/// arks cannot read such an index yet; for git it is one like any other.
#[test]
fn a_name_that_is_not_utf_8_does_not_make_the_index_corrupt() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir);
    let index = dir.join(".git/index");
    let entries = ok(dir, "ls-files -s");
    let mut other = fs::read(&index).unwrap();
    other[12 + 64 + 62] = 0xe9;
    let end = other.len() - 20;
    other.truncate(end);
    other.extend([0; 20]);
    for (line, a) in [
        ("reset -q", "edit"),
        ("reset -q --hard", "a2"),
        ("checkout -q -f", "a2"),
        ("switch -q -f main", "a2"),
        ("read-tree --reset HEAD", "edit"),
    ] {
        fs::write(dir.join("a"), "edit").unwrap();
        fs::write(&index, &other).unwrap();
        ok(dir, line);
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), a, "{line}");
        assert_eq!(ok(dir, "ls-files -s"), entries, "{line}");
    }
    fs::write(&index, &other).unwrap();
    ok(dir, "reset -q --soft HEAD");
    ok(dir, "fsck");
    assert_eq!(fs::read(&index).unwrap(), other);
    let out = run(dir, "status --porcelain");
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(!error.contains("corrupt"), "{error}");
    if error.contains("arks cannot read an index") {
        assert_eq!(out.status.code(), Some(128), "{error}");
    }
}

#[test]
fn other_commands_refuse_cut_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir);
    let index = dir.join(".git/index");
    let good = fs::read(&index).unwrap();
    for kind in [good[..80].to_vec(), count(&good, 3), count(&good, u32::MAX)] {
        for line in ["status", "ls-files", "add a", "rm -q --cached b", "stash"] {
            fs::write(&index, &kind).unwrap();
            let out = run(dir, line);
            assert_eq!(out.status.code(), Some(128), "{line}: {out:?}");
            let error = String::from_utf8(out.stderr).unwrap();
            assert!(error.ends_with("fatal: index file corrupt\n"), "{error}");
            assert_eq!(fs::read(&index).unwrap(), kind, "{line}");
        }
    }
}

#[test]
fn a_file_that_is_no_index_stops_every_command() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir);
    let index = dir.join(".git/index");
    let head = ok(dir, "rev-parse HEAD");
    let good = fs::read(&index).unwrap();
    let mut signature = good.clone();
    signature[0] = b'X';
    let mut version = good.clone();
    version[7] = 9;
    let extension = behind_the_entries(&good, &[&b"abcd\0\0\0\0"[..], &[0; 20]].concat());
    let flags = extended_flags(&good, 1);
    let reserved = extended_flags(&good, 0x8000);
    for (n, kind) in [signature, version, extension, flags, reserved, Vec::new()]
        .iter()
        .enumerate()
    {
        for line in [
            "status",
            "ls-files",
            "add a",
            "reset",
            "reset -- a",
            "reset --hard",
            "reset --soft HEAD~1",
            "checkout -f",
            "switch -f main",
            "read-tree --reset HEAD",
            "fsck",
        ] {
            fs::write(&index, kind).unwrap();
            let out = run(dir, line);
            assert_eq!(out.status.code(), Some(128), "{line}, {n}: {out:?}");
            assert_eq!(&fs::read(&index).unwrap(), kind, "{line}, {n}");
            assert!(!dir.join(".git/index.lock").exists(), "{line}, {n}");
        }
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"edit");
        fs::write(&index, &good).unwrap();
        assert_eq!(ok(dir, "rev-parse HEAD"), head);
    }
}
