//! The path arguments of `ls-files`: gitglossary(7) "pathspec", git-ls-files(1) and the
//! `--*-pathspecs` options of git(1). Every row runs with stock git as well, in the same
//! repository; `ls-files` changes nothing.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The exit code, the output and the message.
fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let mut command = Command::new(program);
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        command.env_remove(name);
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8_lossy(bytes).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn git(dir: &Path, args: &[&str]) {
    let (code, _, said) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {said}");
}

/// Tracked files, of which `a.c` is edited and `d/b.c` is missing, and untracked ones.
fn repository(names: &[&str]) -> TempDir {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    git(root, &["init", "-q", "-b", "main", "."]);
    for dir in ["d/e", "d/new", "new/in"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let usual = ["a.c", "foo", "Up.TXT", "d/a.c", "d/b.c", "d/e/f.c", "old.c"];
    for name in usual.iter().chain(names) {
        fs::write(root.join(name), "one\n").unwrap();
    }
    fs::write(root.join(".gitignore"), "*.o\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "one"]);
    git(root, &["rm", "-q", "old.c"]);
    fs::write(root.join("a.c"), "edited\n").unwrap();
    fs::remove_file(root.join("d/b.c")).unwrap();
    for name in ["u.c", "u.o", "d/new/n.c", "new/n.c", "new/in/i.c"] {
        fs::write(root.join(name), "one\n").unwrap();
    }
    temp
}

fn as_git(root: &Path, dir: &str, args: &[&str]) {
    let git = run("git", &root.join(dir), args);
    let arks = run(ARKS, &root.join(dir), args);
    assert_eq!((arks.0, &arks.1), (git.0, &git.1), "{args:?} in {dir:?}");
    // With `-o` git also warns when the directory of an argument is missing.
    if !args.contains(&"-o") {
        assert_eq!(arks.2, git.2, "{args:?} in {dir:?}");
    }
}

const ARGUMENTS: &[&[&str]] = &[
    &["*.c"],
    &["fo?"],
    &["[f]oo"],
    &["d/*"],
    &["n*"],
    &["*/"],
    &["d"],
    &["new/n.c"],
    &["foo/"],
    &["../*.c"],
    &["*.c", "nothing"],
    &["nothing", "no*"],
    &[":(glob)*.c"],
    &[":(glob)**/*.c"],
    &[":(icase)up.txt"],
    &[":(literal)*.c"],
    &[":(top)*.c"],
    &[":!d"],
    &["*.c", ":!d"],
    &[":(wrong)a"],
    &[""],
    &[],
];

#[test]
fn path_arguments_select_as_in_git() {
    let temp = repository(&[]);
    for options in [
        &[][..],
        &["-s"],
        &["-z"],
        &["-m"],
        &["-d"],
        &["-c", "-m", "-t"],
        &["-o"],
        &["-o", "--exclude-standard"],
        &["-o", "--directory"],
        &["--error-unmatch"],
        &["--error-unmatch", "-m"],
        &["--error-unmatch", "-o"],
    ] {
        for arguments in ARGUMENTS {
            let line = [&["ls-files"], options, arguments].concat();
            as_git(temp.path(), "", &line);
            as_git(temp.path(), "d", &line);
        }
    }
    as_git(temp.path(), "", &["ls-files", "--with-tree=HEAD", "o*"]);
    as_git(temp.path(), "new", &["ls-files", "-o", "--directory"]);
    as_git(temp.path(), "d", &["ls-files", "--full-name"]);
}

#[test]
fn the_options_for_all_arguments_hold() {
    let temp = repository(&[]);
    for option in [
        "--literal-pathspecs",
        "--glob-pathspecs",
        "--noglob-pathspecs",
        "--icase-pathspecs",
    ] {
        for arguments in ARGUMENTS {
            let line = [&[option, "ls-files"][..], arguments].concat();
            as_git(temp.path(), "", &line);
            as_git(temp.path(), "d", &line);
        }
    }
}

/// A name with a wildcard character is found by itself, by the pattern that it is, and with a
/// backslash before the character by nothing else.
#[test]
#[cfg_attr(windows, ignore = "no file has such a name on Windows")]
fn names_with_wildcard_characters() {
    let temp = repository(&["s*r", "star", "b[x]", "bx", "q?", "back\\slash"]);
    for name in [
        "s*r",
        "s\\*r",
        "b[x]",
        "b\\[x\\]",
        "q?",
        "q\\?",
        "back\\\\slash",
    ] {
        as_git(temp.path(), "", &["ls-files", name]);
        as_git(temp.path(), "", &["--literal-pathspecs", "ls-files", name]);
    }
}
