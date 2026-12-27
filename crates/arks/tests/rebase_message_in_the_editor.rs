//! What the user gets in the editor for `reword` and `squash`, and what is left of it.
//!
//! Cite: git-rebase(1), <https://git-scm.com/docs/git-rebase#_interactive_mode>. Every row was
//! measured with git 2.43.0 and 2.56.1.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn run(program: &str, dir: &Path, environment: &[(&str, &str)], args: &[&str]) -> String {
    let out = Command::new(program)
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "a")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "a")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .envs(environment.iter().copied())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{program} {args:?}: {text}");
    String::from_utf8(out.stdout).unwrap()
}

/// Rebase two commits, `2` and one with `message`, with the todo commands `first` and
/// `second`, and an editor that adds a trailer. The offered text and the message left.
fn rebased(message: &str, first: &str, second: &str) -> (String, String) {
    rebased_with(&[], message, first, second)
}

fn rebased_with(settings: &[&str], message: &str, first: &str, second: &str) -> (String, String) {
    let top = tempfile::tempdir().unwrap();
    let dir = top.path().join("r");
    fs::create_dir(&dir).unwrap();
    let arks = |environment: &[(&str, &str)], args: &[&str]| {
        run(env!("CARGO_BIN_EXE_arks"), &dir, environment, args)
    };
    arks(&[], &["init", "-q", "-b", "main"]);
    for (name, message) in [("1", "1"), ("2", "2\n\nbody"), ("3", message)] {
        fs::write(dir.join(name), "").unwrap();
        arks(&[], &["add", name]);
        arks(&[], &["commit", "-q", "-m", message]);
    }
    let program = |name: &str, text: &str| {
        let path = top.path().join(name);
        fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    };
    let offered = top.path().join("offered");
    let editor = program(
        "editor",
        &format!(
            "cp \"$1\" '{}'; echo 'Reviewed-by: b' >>\"$1\"",
            offered.display()
        ),
    );
    let todo = program(
        "todo",
        &format!("sed -i.old -e '1s/^pick/{first}/' -e '2s/^pick/{second}/' \"$1\""),
    );
    let environment = [
        ("GIT_EDITOR", editor.as_str()),
        ("GIT_SEQUENCE_EDITOR", todo.as_str()),
    ];
    let rebase = ["rebase", "-q", "-i", "HEAD~2"];
    arks(&environment, &[settings, &rebase].concat());
    let left = arks(&[], &["log", "-1", "--format=%B"]);
    (fs::read_to_string(offered).unwrap(), left)
}

const NOTES: &str = "\n# Please enter the commit message for your changes. Lines starting\n# with '#' will be ignored, and an empty message aborts the commit.\n";

#[test]
fn an_added_line_is_a_paragraph_of_its_own() {
    let (offered, left) = rebased("3", "pick", "reword");
    assert_eq!(offered, format!("3\n{NOTES}"));
    assert_eq!(left, "3\n\nReviewed-by: b\n\n");
}

#[test]
fn without_the_notes() {
    let settings = ["-c", "commit.status=false"];
    let (offered, left) = rebased_with(&settings, "3\n\nbody", "pick", "reword");
    assert_eq!(offered, "3\n\nbody\n");
    assert_eq!(left, "3\n\nbody\nReviewed-by: b\n\n");
}

#[test]
fn a_squash() {
    for (message, shown, left) in [
        ("3", "3", "3\n\n"),
        ("squash! 2\n\nmore", "# squash! 2\n\nmore", "more\n\n"),
        ("fixup! 2", "# fixup! 2", ""),
    ] {
        let (offered, is) = rebased(message, "pick", "squash");
        let expected = format!(
            "# This is a combination of 2 commits.\n# This is the 1st commit message:\n\n2\n\nbody\n\n# This is the commit message #2:\n\n{shown}\n{NOTES}"
        );
        assert_eq!(offered, expected, "{message}");
        let expected = format!("2\n\nbody\n\n{left}Reviewed-by: b\n\n");
        assert_eq!(is, expected, "{message}");
    }
}

#[test]
fn a_fixup_whose_message_replaces_the_first() {
    let (offered, left) = rebased("amend! 2\n\nnew", "pick", "fixup -c");
    let shown = "will be skipped:\n\n# 2\n#\n# body\n\n# This is the commit message #2:\n\n# amend! 2\n\nnew\n";
    assert!(offered.ends_with(&format!("{shown}{NOTES}")), "{offered}");
    assert_eq!(left, "new\n\nReviewed-by: b\n\n");
}
