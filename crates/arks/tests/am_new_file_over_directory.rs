//! A mail adds the file `f` where the user has a directory `f` with a file that git does not
//! track: `am` stops and the file stays, with and without `-3`.
//! Measured with git 2.43.0 and 2.56.1. Cite: <https://git-scm.com/docs/git-am>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The exit code and what `program` writes.
fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", message]);
}

#[test]
fn a_new_file_does_not_replace_a_directory() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for exclude in ["", "in\n", "f/\n"] {
        let outer = TempDir::new().unwrap();
        let dir = outer.path().join("r");
        fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "core.autocrlf", "false"]);
        write(&dir, "a", "a\n");
        write(&dir, "y", "y\n");
        commit(&dir, "base");
        git(&dir, &["checkout", "-qb", "side"]);
        write(&dir, "a", "theirs\n");
        write(&dir, "f", "theirs\n");
        commit(&dir, "side");
        let mail = git(&dir, &["format-patch", "-1", "-o", "../mails"]);
        git(&dir, &["checkout", "-q", "main"]);
        write(&dir, "y", "main\n");
        commit(&dir, "ahead");
        write(&dir, ".git/info/exclude", exclude);
        for options in [&["am", "-q"][..], &["am", "-q", "-3"]] {
            for program in ["git", ARKS] {
                write(&dir, "f/in", "mine\n");
                let before = git(&dir, &["rev-parse", "HEAD"]) + &git(&dir, &["ls-files", "-s"]);
                let (code, text) = run(program, &dir, &[options, &[mail.trim()]].concat());
                let name = format!("{program} {options:?}, ignored: {exclude:?}: {text}");
                assert_eq!(code, Some(128), "{name}");
                let mine = fs::read_to_string(dir.join("f/in"));
                assert_eq!(mine.unwrap(), "mine\n", "{name}");
                let after = git(&dir, &["rev-parse", "HEAD"]) + &git(&dir, &["ls-files", "-s"]);
                assert_eq!(after, before, "{name}");
                // The other file of the mail is written by then.
                assert_eq!(
                    fs::read_to_string(dir.join("a")).unwrap(),
                    "theirs\n",
                    "{name}"
                );
                run("git", &dir, &["am", "--quit"]);
                git(&dir, &["reset", "-q", "--hard"]);
            }
        }
    }
}

/// The next mail after a skipped one adds the file.
#[test]
fn a_new_file_after_a_skipped_mail_does_not_replace_a_directory() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for exclude in ["", "in\n", "f/\n"] {
        let outer = TempDir::new().unwrap();
        let dir = outer.path().join("r");
        fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "core.autocrlf", "false"]);
        write(&dir, "a", "a\n");
        commit(&dir, "base");
        git(&dir, &["checkout", "-qb", "side"]);
        write(&dir, "a", "theirs\n");
        commit(&dir, "stops");
        write(&dir, "f", "theirs\n");
        commit(&dir, "adds f");
        let mails = git(&dir, &["format-patch", "-2", "-o", "../mails"]);
        let mails: Vec<&str> = mails.lines().collect();
        git(&dir, &["checkout", "-q", "main"]);
        write(&dir, "a", "main\n");
        commit(&dir, "ahead");
        write(&dir, ".git/info/exclude", exclude);
        let state = || {
            let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
            let tracked = git(&dir, &["ls-files", "-s"]);
            [
                git(&dir, &["rev-parse", "HEAD"]),
                tracked,
                read("a"),
                read("f/in"),
            ]
        };
        for program in ["git", ARKS] {
            write(&dir, "f/in", "mine\n");
            let before = state();
            let (code, _) = run(program, &dir, &[&["am", "-q"], &mails[..]].concat());
            assert_eq!(code, Some(128), "{program}, ignored: {exclude:?}");
            let (code, text) = run(program, &dir, &["am", "--skip"]);
            let name = format!("{program}, ignored: {exclude:?}: {text}");
            assert_eq!(code, Some(128), "{name}");
            assert_eq!(state(), before, "{name}");
            run("git", &dir, &["am", "--quit"]);
        }
    }
}
