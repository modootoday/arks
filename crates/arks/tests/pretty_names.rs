//! The names that `--format` and `--pretty` take, the settings `format.pretty` and
//! `pretty.<name>`, and commits as mails.
//!
//! Cite: <https://git-scm.com/docs/pretty-formats>, <https://git-scm.com/docs/git-config>.
//! Every row was measured with git 2.43.0 and 2.56.1.

use std::path::Path;
use std::process::{Command, Output};

const TITLE: &str = "a title that has more letters than a line of a mail is meant to have";

/// Two commits without a change.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    ok(at, &["init", "-q", "-b", "main"]);
    let body = "text\nFrom here\n>From there";
    for message in [["-m", TITLE, "-m", body], ["-m", "té", "-m", "b"]] {
        let commit = ["commit", "-q", "--allow-empty"];
        ok(at, &[&commit[..], &message[..]].concat());
    }
    dir
}

fn run(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A. B")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com")
            .env(format!("GIT_{who}_DATE"), "1000000000 +0200");
    }
    command.output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, args);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

/// The refusal of a command that ends with 128.
fn refusal(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, args);
    assert_eq!(out.status.code(), Some(128), "{args:?}");
    assert!(out.stdout.is_empty(), "{args:?}");
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn a_commit_can_be_shown_as_a_reference() {
    let dir = repository();
    let at = dir.path();
    let id = ok(at, &["rev-parse", "HEAD"]);
    let id = id.trim();
    let line = format!("{} (té, 2001-09-09)\n", &id[..7]);
    for name in ["reference", "ref"] {
        for option in ["--format", "--pretty"] {
            let format = format!("{option}={name}");
            assert_eq!(ok(at, &["log", "-1", &format]), line);
            assert_eq!(ok(at, &["show", "-s", &format]), line);
            let listed = ok(at, &["rev-list", "-1", &format, "HEAD"]);
            assert_eq!(listed, format!("commit {id}\n{line}"));
        }
    }
    // The date is a short one unless the command says something else.
    let log = ["-c", "log.date=raw", "log", "-1", "--format=reference"];
    assert_eq!(ok(at, &log), line);
    assert_eq!(
        ok(at, &[&log[..], &["--date=raw"]].concat()),
        format!("{} (té, 1000000000 +0200)\n", &id[..7])
    );
    assert_eq!(
        ok(at, &["log", "-1", "--format=reference", "--format=%ad"]),
        "2001-09-09\n"
    );
    let list = ok(at, &["shortlog", "--format=reference", "HEAD~1.."]);
    assert_eq!(list, format!("A. B (1):\n      {line}\n"));
}

#[test]
fn a_setting_gives_a_format_a_name() {
    let dir = repository();
    let at = dir.path();
    for (name, value) in [
        ("mine", "format:<%s>"),
        ("lines", "tformat:[%s]"),
        ("plain", "%s"),
        ("other", "plain"),
        ("circle", "round"),
        ("round", "circle"),
        ("full", "%s"),
    ] {
        ok(at, &["config", &format!("pretty.{name}"), value]);
    }
    for (name, want) in [
        ("mine", "<té>"),
        ("mi", "<té>"),
        ("lines", "[té]\n"),
        ("plain", "té\n"),
        ("other", "té\n"),
    ] {
        let format = format!("--format={name}");
        assert_eq!(ok(at, &["log", "-1", &format]), want, "{name}");
    }
    // A name of git's own stays what it is.
    let full = ok(at, &["log", "-1", "--format=full"]);
    assert!(full.contains("\nCommit: A. B <a@example.com>\n"), "{full}");
    assert_eq!(
        refusal(at, &["log", "-1", "--format=circle"]),
        "fatal: invalid --pretty format: 'circle' references an alias which points to itself\n"
    );
}

#[test]
fn a_name_that_nothing_has_is_refused() {
    let dir = repository();
    for command in [
        &["log"][..],
        &["show"],
        &["show", "HEAD:"],
        &["rev-list", "HEAD"],
        &["diff-tree", "HEAD"],
        &["shortlog", "HEAD"],
    ] {
        for name in ["nope", "format", "t", "oneline "] {
            for option in ["--format", "--pretty"] {
                let format = format!("{option}={name}");
                let mut args = command.to_vec();
                args.insert(1, &format);
                assert_eq!(
                    refusal(dir.path(), &args),
                    format!("fatal: invalid --pretty format: {name}\n"),
                    "{args:?}"
                );
            }
        }
    }
}

#[test]
fn a_setting_chooses_the_format_of_log_and_show() {
    let dir = repository();
    let at = dir.path();
    let id = ok(at, &["rev-parse", "HEAD"]);
    let with = |format: &str, args: &[&str]| {
        let setting = format!("format.pretty={format}");
        ok(at, &[&["-c", &setting], args].concat())
    };
    assert_eq!(with("%s", &["log", "-1"]), "té\n");
    assert_eq!(with("format:%s", &["show", "-s"]), "té");
    assert_eq!(
        with("oneline", &["log", "-1"]),
        format!("{} té\n", id.trim())
    );
    assert_eq!(with("%s", &["log", "-1", "--format=%an"]), "A. B\n");
    let medium = with("%s", &["log", "-1", "--pretty"]);
    assert!(medium.contains("\nDate:   Sun Sep 9 03:46:40 2001 +0200\n"));
    // Commands for scripts do not read it.
    assert_eq!(with("%s", &["rev-list", "-1", "HEAD"]), id);
    assert_eq!(
        refusal(at, &["-c", "format.pretty=nope", "log", "--format=%s"]),
        "fatal: invalid --pretty format: nope\n"
    );
}

#[test]
fn a_commit_can_be_shown_as_a_mail() {
    let dir = repository();
    let at = dir.path();
    let ids = ok(at, &["rev-list", "HEAD"]);
    let (second, first) = ids.trim().split_once('\n').unwrap();
    let from = |id: &str| format!("From {id} Mon Sep 17 00:00:00 2001\n");
    let who = "From: \"A. B\" <a@example.com>\nDate: Sun, 9 Sep 2001 03:46:40 +0200\n";
    let second_mail = |subject: &str| {
        let text = "MIME-Version: 1.0\nContent-Type: text/plain; charset=UTF-8\n\
                    Content-Transfer-Encoding: 8bit\n\nb\n";
        format!("{}{who}Subject: {subject}\n{text}", from(second))
    };
    let (start, end) = TITLE.split_at(TITLE.find(" to have").unwrap());
    let first_mail = |mark: &str| {
        let subject = format!("Subject: [PATCH] {start}\n{end}\n");
        let body = format!("text\n{mark}From here\n{mark}>From there\n");
        format!("{}{who}{subject}\n{body}", from(first))
    };
    let encoded = second_mail("[PATCH] =?UTF-8?q?t=C3=A9?=");
    for (name, mark) in [("email", ""), ("mboxrd", ">")] {
        let format = format!("--format={name}");
        assert_eq!(
            ok(at, &["log", &format]),
            format!("{encoded}\n{}", first_mail(mark))
        );
    }
    assert_eq!(ok(at, &["show", "-s", "--format=email"]), encoded);
    assert_eq!(
        ok(
            at,
            &["log", "-1", "--format=email", "--no-encode-email-headers"]
        ),
        second_mail("[PATCH] té")
    );
    let prefix = ["-c", "format.subjectPrefix=X", "log", "-1"];
    assert_eq!(
        ok(at, &[&prefix[..], &["--format=email"]].concat()),
        second_mail("[X] =?UTF-8?q?t=C3=A9?=")
    );
    // Commands for scripts write the subject as it is.
    let tree = ["diff-tree", "-s", "--root", "--always", "--format=email"];
    assert_eq!(ok(at, &[&tree[..], &["HEAD"]].concat()), second_mail("té"));
}
