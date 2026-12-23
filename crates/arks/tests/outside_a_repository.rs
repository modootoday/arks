//! What a command says where it finds no repository, and its exit status.

use std::fs;
use std::path::Path;
use std::process::Command;

const NONE: &str = "fatal: not a git repository (or any of the parent directories): .git\n";

fn run(name: &str, dir: &Path, git_dir: Option<&str>, args: &str) -> (Option<i32>, String) {
    let mut arks = Command::new(env!("CARGO_BIN_EXE_arks"));
    arks.current_dir(dir)
        .env("ARKS_PERSONALITY", name)
        .env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap())
        .args(args.split(' ').filter(|a| !a.is_empty()));
    match git_dir {
        Some(value) => arks.env("GIT_DIR", value),
        None => arks.env_remove("GIT_DIR"),
    };
    let out = arks.output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn with(text: &str) -> (Option<i32>, String) {
    (Some(128), text.to_string())
}

/// A directory that holds `f` and, when `git` is given, a `.git` file of that text.
fn place(git: Option<&str>) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("d");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("f"), "one\n").unwrap();
    if let Some(text) = git {
        fs::write(dir.join(".git"), text).unwrap();
    }
    (tmp, dir)
}

#[test]
fn every_command_ends_with_128() {
    let (_tmp, dir) = place(None);
    for args in [
        "add",
        "add f",
        "bisect",
        "branch",
        "cat-file -p HEAD",
        "commit -m x",
        "config --local -l",
        "for-each-ref",
        "hash-object -w f",
        "log",
        "ls-files",
        "rev-parse --git-dir",
        "rev-parse --is-inside-work-tree",
        "show",
        "status",
        "update-ref HEAD x",
        "worktree list",
    ] {
        let (code, said) = run("git", &dir, None, args);
        assert_eq!(code, Some(128), "{args}: {said}");
        if args != "config --local -l" {
            assert_eq!(said, NONE, "{args}");
        }
    }
    // The name the program is called by changes nothing.
    assert_eq!(run("arks", &dir, None, "rev-parse --git-dir"), with(NONE));
    assert_eq!(run("arks", &dir, None, "status").0, Some(128));
}

#[test]
fn a_git_directory_that_is_named_is_named_again() {
    let (_tmp, dir) = place(None);
    let want = with("fatal: not a git repository: 'gone'\n");
    assert_eq!(run("git", &dir, Some("gone"), "status"), want);
    assert_eq!(run("git", &dir, None, "--git-dir=gone log"), want);
}

#[test]
fn a_directory_that_cannot_be_entered_ends_with_128() {
    let (_tmp, dir) = place(None);
    let (code, said) = run("git", &dir, None, "-C gone status");
    assert_eq!(code, Some(128));
    assert!(
        said.starts_with("fatal: cannot change to 'gone': "),
        "{said}"
    );
    assert!(!said.contains("os error"), "{said}");
}

#[test]
fn commands_with_words_of_their_own() {
    let (_tmp, dir) = place(None);
    assert_eq!(
        run("git", &dir, None, "bundle create b HEAD"),
        with("fatal: Need a repository to create a bundle.\n")
    );
    let (code, said) = run("git", &dir, None, "diff f");
    assert_eq!(code, Some(129));
    assert!(said.starts_with("warning: Not a git repository."), "{said}");
}

#[test]
fn a_git_directory_without_content_does_not_end_the_search() {
    let (_tmp, dir) = place(None);
    assert_eq!(run("git", &dir, None, "init -q").0, Some(0));
    let below = dir.join("sub");
    fs::create_dir_all(below.join(".git")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(&below)
        .env("ARKS_PERSONALITY", "git")
        .args(["rev-parse", "--show-prefix"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "sub/\n");
}

#[cfg(unix)]
#[test]
fn a_git_file_that_names_no_repository() {
    for (text, want) in [
        ("junk\n", "invalid gitfile format: DIR/.git"),
        ("gitdir:x\n", "invalid gitfile format: DIR/.git"),
        ("gitdir: \n", "no path in gitfile: DIR/.git"),
        ("gitdir: /gone\n", "not a git repository: /gone"),
    ] {
        let (_tmp, dir) = place(Some(text));
        let want = want.replace("DIR", dir.to_str().unwrap());
        assert_eq!(
            run("git", &dir, None, "status"),
            with(&format!("fatal: {want}\n")),
            "{text}"
        );
    }
}
