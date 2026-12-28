//! `log -z` and `show -z`: a NUL parts the commits.
//!
//! Cite: <https://git-scm.com/docs/git-log> (`-z`). Every row was measured with git 2.43.0 and
//! 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

fn output(dir: &Path, args: &str) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args.split(' '))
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
    assert!(out.status.success(), "{args}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

/// Two commits, `one` and `two`, that write the file `f`.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    output(at, "init -q -b main");
    for name in ["one", "two"] {
        fs::write(at.join("f"), format!("{name}\n")).unwrap();
        output(at, "add f");
        output(at, &format!("commit -q -m {name}"));
    }
    dir
}

#[test]
fn a_nul_ends_or_parts_the_commits() {
    let dir = repository();
    for (args, want) in [
        ("log -z --format=%s", "two\0one\0"),
        ("log -z --pretty=format:%s", "two\0one"),
        ("log -z --format=%B", "two\n\0one\n\0"),
        ("log -z --format=", ""),
        ("show -z -s --format=%s HEAD HEAD~1", "two\0one\0"),
        ("log -z --graph --format=%s", "* two\0* one\0"),
        ("log -z --graph --pretty=format:%B", "* two\n\0* one\n"),
        // The line between the text and the files stays.
        ("log -z --name-only --format=%s", "two\0\nf\0one\0\nf\0"),
        (
            "log -z --name-only --pretty=format:%s",
            "two\nf\0\0one\nf\0",
        ),
        ("log --format=%s", "two\none\n"),
    ] {
        assert_eq!(output(dir.path(), args), want, "{args}");
    }
}

#[test]
fn a_nul_ends_the_short_lines() {
    let dir = repository();
    let text = output(dir.path(), "log -z --oneline");
    assert!(
        text.ends_with(" one\0") && text.contains(" two\0"),
        "{text:?}"
    );
    assert!(!text.contains('\n'), "{text:?}");
}

#[test]
fn a_nul_stands_between_the_counts_and_the_patch() {
    let dir = repository();
    for command in ["log -z -1 -p --stat", "diff -z -p --stat HEAD~1 HEAD"] {
        let text = output(dir.path(), command);
        assert!(text.contains("(-)\n\0diff --git "), "{command}: {text:?}");
    }
}

#[test]
fn the_long_forms_are_parted_too() {
    let dir = repository();
    for args in [
        "log -z",
        "log -z -p",
        "log -z --stat",
        "show -z -s HEAD HEAD~1",
    ] {
        let text = output(dir.path(), args);
        let records: Vec<&str> = text.split('\0').collect();
        assert_eq!(records.len(), 2, "{args}: {text:?}");
        for record in records {
            assert!(record.starts_with("commit "), "{args}: {text:?}");
            assert!(record.ends_with('\n'), "{args}: {text:?}");
            assert!(!record.ends_with("\n\n"), "{args}: {text:?}");
        }
    }
}
