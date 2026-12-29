//! Options of `restore`, `reset` and `checkout` that exclude each other stop the command before
//! anything is written, compared with stock git, which is only a test oracle.
//! <https://git-scm.com/docs/git-restore>, <https://git-scm.com/docs/git-reset>,
//! <https://git-scm.com/docs/git-checkout>
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};

const NEITHER: &str = "fatal: neither '--staged' or '--worktree' is specified\n";
const MIXED: &str = "fatal: the option '-N' requires '--mixed'\n";
const OVERLAY: &str = "fatal: options '-p' and '--overlay' cannot be used together\n";
const FROM_FILE: &str =
    "fatal: options '--pathspec-from-file' and '--patch' cannot be used together\n";
const MERGE: &str = "fatal: options '--merge' and '--patch' cannot be used together\n";
const MODE: &str = "fatal: options '--patch' and '--{hard,mixed,soft}' cannot be used together\n";
const FORCE: &str = "fatal: '--force' cannot be used with updating paths\n";

const REFUSED: &[(&str, &str)] = &[
    ("restore --no-worktree a", NEITHER),
    ("restore --no-worktree -s HEAD~1 a", NEITHER),
    ("restore --worktree --no-worktree a", NEITHER),
    ("restore --no-staged a", NEITHER),
    ("restore -S --no-staged a", NEITHER),
    ("restore --no-worktree --ours a", NEITHER),
    ("restore --no-worktree --pathspec-from-file=list", NEITHER),
    ("restore --no-worktree -p a", NEITHER),
    ("reset -N --hard", MIXED),
    ("reset -N --hard HEAD~1", MIXED),
    ("reset -N --soft HEAD~1", MIXED),
    ("reset -N --keep", MIXED),
    ("reset -N --merge", MIXED),
    (
        "reset -N --hard -- a",
        "fatal: Cannot do hard reset with paths.\n",
    ),
    ("restore -p --overlay a", OVERLAY),
    ("restore -p --pathspec-from-file=list", FROM_FILE),
    ("restore -p --pathspec-from-file=none", FROM_FILE),
    ("restore -p --merge a", MERGE),
    ("checkout -p --overlay a", OVERLAY),
    ("checkout -p --pathspec-from-file=list", FROM_FILE),
    ("checkout -p -m a", MERGE),
    ("checkout -p -f a", FORCE),
    ("reset -p --hard", MODE),
    ("reset -p --mixed", MODE),
    ("reset -p --pathspec-from-file=list", FROM_FILE),
];

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap()
}

/// Two commits of `a` and `b`, another version of `b` in the index, and both edited after that.
fn repository(dir: &Path) {
    let arks = |args: &[&str]| {
        let out = run(env!("CARGO_BIN_EXE_arks"), dir, args);
        assert!(out.status.success(), "{args:?}");
    };
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    arks(&["init", "-q", "-b", "main", "."]);
    for text in ["one\n", "two\n"] {
        write("a", text);
        write("b", text);
        arks(&["add", "a", "b"]);
        arks(&["commit", "-q", "-m", "c"]);
    }
    write("b", "staged\n");
    arks(&["add", "b"]);
    write("a", "edited\n");
    write("b", "edited\n");
    write("list", "a\n");
}

/// The commit, the index and both files.
fn state(dir: &Path) -> Vec<Vec<u8>> {
    let arks = |args: &[&str]| run(env!("CARGO_BIN_EXE_arks"), dir, args).stdout;
    let file = |name: &str| std::fs::read(dir.join(name)).unwrap();
    vec![
        arks(&["rev-parse", "HEAD"]),
        arks(&["ls-files", "-s"]),
        file("a"),
        file("b"),
    ]
}

#[test]
fn nothing_is_written_when_options_exclude_each_other() {
    let mut programs = vec![env!("CARGO_BIN_EXE_arks")];
    if Command::new("git").arg("--version").output().is_ok() {
        programs.push("git");
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir);
    let before = state(dir);
    for program in programs {
        for (command, message) in REFUSED {
            let args: Vec<&str> = command.split(' ').collect();
            let out = run(program, dir, &args);
            let told = String::from_utf8_lossy(&out.stderr);
            assert_eq!(told, *message, "{program}: {command}");
            assert_eq!(out.status.code(), Some(128), "{program}: {command}");
            assert_eq!(state(dir), before, "{program}: {command}");
        }
    }
}

#[test]
fn the_last_of_an_option_and_its_no_form_counts() {
    for (command, a, staged) in [
        ("restore --no-staged --worktree a", "two\n", true),
        ("restore --no-worktree --worktree a", "two\n", true),
        ("restore --no-worktree --staged b", "edited\n", false),
        ("reset -N --hard --mixed -q", "edited\n", false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        repository(dir);
        let args: Vec<&str> = command.split(' ').collect();
        let out = run(env!("CARGO_BIN_EXE_arks"), dir, &args);
        assert_eq!(out.status.code(), Some(0), "{command}");
        assert_eq!(
            std::fs::read_to_string(dir.join("a")).unwrap(),
            a,
            "{command}"
        );
        let diff = run(
            env!("CARGO_BIN_EXE_arks"),
            dir,
            &["diff", "--cached", "--name-only"],
        );
        assert_eq!(!diff.stdout.is_empty(), staged, "{command}");
    }
}
