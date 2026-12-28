//! What `shortlog` writes for a commit, and what it groups by.
//!
//! Cite: <https://git-scm.com/docs/git-shortlog> (`[PATCH]`, `--group`).
//! Every row was measured with git 2.43.0 and 2.56.1.

use std::path::Path;
use std::process::Command;

fn output(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for (who, name) in [("AUTHOR", "abc"), ("COMMITTER", "kim")] {
        command
            .env(format!("GIT_{who}_NAME"), name)
            .env(format!("GIT_{who}_EMAIL"), format!("{name}@example.com"))
            .env(format!("GIT_{who}_DATE"), "1000000000 +0000");
    }
    let out = command.output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

fn repository(messages: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    output(dir.path(), &["init", "-q", "-b", "main"]);
    for message in messages {
        let commit = ["commit", "-q", "--allow-empty", "--allow-empty-message"];
        output(dir.path(), &[&commit[..], &["-m", message]].concat());
    }
    dir
}

#[test]
fn a_patch_sign_before_the_text_is_dropped() {
    let dir = repository(&["one"]);
    for (format, want) in [
        ("[PATCH] %s", "one"),
        ("[PATCH 1/2] %s", "one"),
        ("[PATCHx]%x09%s", "one"),
        (" [PATCH] %s", "one"),
        ("[PATCH] [PATCH] %s", "[PATCH] one"),
        ("[PATCH v2 [3]] %s", "] one"),
        ("[PATCH]%n", ""),
        ("[PATCH]%n%s", ""),
        ("[PATCH]%x09%x0c%s", "\u{c}one"),
        ("%x0c%s", "\u{c}one"),
        ("[PATCH %s", "[PATCH one"),
        ("[PATCH%n]%s", "[PATCH ]one"),
        ("[patch] %s", "[patch] one"),
        ("[RFC PATCH] %s", "[RFC PATCH] one"),
        ("a [PATCH] %s", "a [PATCH] one"),
    ] {
        let args = ["shortlog", &format!("--format={format}"), "HEAD"];
        let want = format!("abc (1):\n      {want}\n\n");
        assert_eq!(output(dir.path(), &args), want, "{format}");
    }
}

#[test]
fn a_commit_without_text_is_none() {
    let dir = repository(&["[PATCH] one", ""]);
    let got = output(dir.path(), &["shortlog", "HEAD"]);
    assert_eq!(got, "abc (2):\n      one\n      <none>\n\n");
    let got = output(dir.path(), &["shortlog", "--format=", "HEAD"]);
    assert_eq!(got, "abc (2):\n      <none>\n      <none>\n\n");
    let got = output(dir.path(), &["shortlog", "--format=%n", "HEAD"]);
    assert_eq!(got, "abc (2):\n      \n      \n\n");
}

#[test]
fn a_group_can_be_a_format() {
    let dir = repository(&["one"]);
    for (group, want) in [
        ("%an%x2c%s", "abc,one"),
        ("a%", "a%"),
        ("format:%an", "abc"),
        ("FORMAT:%an", "FORMAT:abc"),
        ("Author", "abc"),
        ("COMMITTER", "kim"),
    ] {
        let args = ["shortlog", "-s", &format!("--group={group}"), "HEAD"];
        assert_eq!(output(dir.path(), &args), format!("     1\t{want}\n"));
    }
}
