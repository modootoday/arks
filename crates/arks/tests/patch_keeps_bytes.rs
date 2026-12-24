//! `format-patch`, `log -p` and `show` write the lines of a file byte for byte, also when the
//! file is not UTF-8.
//!
//! Cite: <https://git-scm.com/docs/git-format-patch>, <https://git-scm.com/docs/git-log>
//! (`-p`, `-L`, `--cc`, `--word-diff`, `--graph`), <https://git-scm.com/docs/git-show>. The
//! expected bytes are in the test; the installed git (host, advisory) reads the mails too.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap()
}

fn arks(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = run(ARKS, dir, args);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {error}");
    out.stdout
}

fn has(text: &[u8], part: &[u8]) -> bool {
    text.windows(part.len()).any(|bytes| bytes == part)
}

fn commit(dir: &Path, message: &str, content: &[u8]) {
    fs::write(dir.join("f"), content).unwrap();
    arks(dir, &["add", "f"]);
    arks(dir, &["commit", "-qm", message]);
}

fn repository(contents: &[&[u8]]) -> (TempDir, PathBuf) {
    let outer = TempDir::new().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir(&dir).unwrap();
    arks(&dir, &["init", "-q", "-b", "main"]);
    arks(&dir, &["config", "core.autocrlf", "false"]);
    for (number, content) in contents.iter().enumerate() {
        commit(&dir, &format!("commit {number}"), content);
    }
    (outer, dir)
}

/// Contents before and after: the bytes that are not UTF-8 are in a line that is added, that
/// is removed, or that stands beside the change.
const CASES: [(&str, &[u8], &[u8]); 8] = [
    ("added", b"1\n2\n", b"1\ncaf\xe9\n2\n"),
    ("removed", b"1\ncaf\xe9\n2\n", b"1\n2\n"),
    ("beside", b"caf\xe9\n2\n", b"caf\xe9\ntwo\n"),
    ("Latin-1 and UTF-8", b"1\n", b"caf\xe9 caf\xc3\xa9\n1\n"),
    (
        "CP949",
        b"\xb0\xa1\n1\n",
        b"\xb0\xa1\n\xb3\xaa \xb4\xd9\n1\n",
    ),
    ("UTF-16 without NUL", b"1\n", b"\xff\xfe\x98\xb0\n1\n"),
    (
        "the replacement character",
        b"1\n",
        b"\xef\xbf\xbd \xe9\n1\n",
    ),
    ("NUL", b"\xe9\x00\n", b"\xe8\x00\n"),
];

#[test]
fn a_mail_brings_the_same_bytes() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for (name, old, new) in CASES {
        let (_outer, dir) = repository(&[old, new]);
        let tree = arks(&dir, &["rev-parse", "HEAD^{tree}"]);
        for options in [&[][..], &["--attach"], &["--inline"], &["--no-stat"]] {
            let args = [&["format-patch", "--stdout", "-1"], options].concat();
            fs::write(dir.join("../mail"), arks(&dir, &args)).unwrap();
            arks(&dir, &["format-patch", "-q", "-1", "-o", "../out"]);
            arks(&dir, &["tag", "-f", "sent"]);
            for mail in ["../mail", "../out/0001-commit-1.patch"] {
                arks(&dir, &["reset", "-q", "--hard", "sent~1"]);
                let out = run("git", &dir, &["am", mail]);
                let error = String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success(), "{name} {options:?} {mail}: {error}");
                let seen = arks(&dir, &["rev-parse", "HEAD^{tree}"]);
                assert_eq!(seen, tree, "{name} {options:?} {mail}");
                assert_eq!(fs::read(dir.join("f")).unwrap(), new, "{name}");
            }
            arks(&dir, &["reset", "-q", "--hard", "sent"]);
        }
    }
}

#[test]
fn log_and_show_write_the_bytes_of_the_file() {
    let (_outer, dir) = repository(&[b"1\ncaf\xe9\n2\n", b"1\ncaf\xe8\n2\n"]);
    let plain: [&[u8]; 2] = [b"\n-caf\xe9\n", b"\n+caf\xe8\n"];
    let rows: [(&[&str], [&[u8]; 2]); 10] = [
        (&["show"], plain),
        (&["show", "-L2,2:f"], [b"\n+caf\xe8\n", b"\n+caf\xe8\n"]),
        (&["log", "-p", "-1"], plain),
        (&["log", "-p", "-1", "-m"], plain),
        (&["log", "-1", "-L2,2:f"], plain),
        (&["log", "-p", "-1", "--format="], plain),
        (
            &["log", "-p", "-1", "--graph"],
            [b"-caf\xe9\n", b"+caf\xe8\n"],
        ),
        (
            &["log", "-p", "-1", "--line-prefix=> "],
            [b"\n> -caf\xe9\n", b"\n> +caf\xe8\n"],
        ),
        (
            &["log", "-p", "-1", "--color=always"],
            [b"-caf\xe9", b"caf\xe8"],
        ),
        (
            &["log", "-p", "-1", "--word-diff"],
            [b"[-caf\xe9-]", b"{+caf\xe8+}"],
        ),
    ];
    for (args, parts) in rows {
        let text = arks(&dir, args);
        for part in parts {
            assert!(has(&text, part), "{args:?}: {}", text.escape_ascii());
        }
        assert!(!has(&text, b"\xef\xbf\xbd"), "{args:?}");
    }
}

#[test]
fn a_merge_is_shown_with_the_bytes_of_the_file() {
    let (_outer, dir) = repository(&[b"1\n2\n3\n"]);
    arks(&dir, &["checkout", "-qb", "side"]);
    commit(&dir, "side", b"1\nside\xe9\n3\n");
    arks(&dir, &["checkout", "-q", "main"]);
    commit(&dir, "ours", b"1\nours\xe8\n3\n");
    run(ARKS, &dir, &["merge", "-q", "side"]);
    commit(&dir, "merge", b"1\nboth\xea\n3\n");
    let rows: [(&[&str], &[u8]); 4] = [
        (&["show"], b"\n- ours\xe8\n -side\xe9\n++both\xea\n"),
        (
            &["log", "-1", "--cc"],
            b"\n- ours\xe8\n -side\xe9\n++both\xea\n",
        ),
        (
            &["log", "-1", "-c", "-p"],
            b"\n- ours\xe8\n -side\xe9\n++both\xea\n",
        ),
        (&["show", "--remerge-diff"], b"\n+both\xea\n"),
    ];
    for (args, part) in rows {
        let text = arks(&dir, args);
        assert!(has(&text, part), "{args:?}: {}", text.escape_ascii());
        assert!(!has(&text, b"\xef\xbf\xbd"), "{args:?}");
    }
}

#[test]
fn check_shows_the_bytes_of_the_line() {
    let (_outer, dir) = repository(&[b"1\n", b"1\ncaf\xe9 \n"]);
    let rows: [&[&str]; 2] = [
        &["diff", "--check", "HEAD~1", "HEAD"],
        &["log", "-1", "--check"],
    ];
    for args in rows {
        let text = run(ARKS, &dir, args).stdout;
        assert!(
            has(&text, b"\n+caf\xe9 \n"),
            "{args:?}: {}",
            text.escape_ascii()
        );
    }
}

#[test]
fn range_diff_sees_a_change_in_such_a_byte() {
    let lines = |last: &[u8]| {
        let text: String = (1..=40).map(|n| format!("{n}\n")).collect();
        [text.as_bytes(), last].concat()
    };
    let (_outer, dir) = repository(&[b"0\n", &lines(b"caf\xe9\n")]);
    arks(&dir, &["branch", "old"]);
    fs::write(dir.join("f"), lines(b"caf\xe8\n")).unwrap();
    arks(&dir, &["commit", "-qa", "--amend", "--no-edit"]);
    let changed: [&[u8]; 2] = [b"-+caf\xe9\n", b"++caf\xe8\n"];
    let interdiff: [&[u8]; 2] = [b"\n  -caf\xe9\n", b"\n  +caf\xe8\n"];
    let mail = ["format-patch", "--stdout", "-1"];
    let rows: [(&[&str], [&[u8]; 2]); 4] = [
        (&["range-diff", "old~1..old", "main~1..main"], changed),
        (
            &["range-diff", "--no-dual-color", "old~1", "old", "main"],
            changed,
        ),
        (&[&mail[..], &["--range-diff=old"]].concat(), changed),
        (&[&mail[..], &["--interdiff=old"]].concat(), interdiff),
    ];
    for (args, parts) in rows {
        let text = arks(&dir, args);
        for part in parts {
            assert!(has(&text, part), "{args:?}: {}", text.escape_ascii());
        }
        assert!(!has(&text, b"\xef\xbf\xbd"), "{args:?}");
    }
    let same = arks(&dir, &["range-diff", "main~1..main", "main~1..main"]);
    assert!(same.is_empty() || has(&same, b" = "));
}
