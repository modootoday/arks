//! `stash` and `--autostash` with a file that `rm --cached` took out of the index and that is
//! still there, and with a new file that is staged and gone (#1550), compared with git.
//! Cite: <https://git-scm.com/docs/git-stash> (DISCUSSION: `W` "records the state of the working
//! tree") and <https://git-scm.com/docs/git-rebase> (`--autostash`).

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Exit code, standard output and standard error.
fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// `write n x` writes a file and `delete n` removes one; everything else is a command of git.
fn step(dir: &Path, step: &str) {
    let words: Vec<&str> = step.split(' ').collect();
    match words[..] {
        ["write", name, text] => {
            let file = dir.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, format!("{text}\n")).unwrap();
        }
        ["delete", name] => fs::remove_file(dir.join(name)).unwrap(),
        _ => assert_eq!(run("git", dir, &words).0, Some(0), "{step}"),
    }
}

/// `a` and `b` on `main`, and `up` with one more file.
fn repository(steps: &[&str]) -> TempDir {
    let outer = TempDir::new().unwrap();
    let base = [
        "init -q -b main",
        "config core.autocrlf false",
        "config core.ignorecase false",
        "write a one",
        "write b one",
        "write d/f one",
        "add .",
        "commit -qm one",
        "checkout -qb up",
        "write u up",
        "add u",
        "commit -qm up",
        "checkout -q main",
        "write o own",
        "add o",
        "commit -qm own",
    ];
    for one in base.iter().chain(steps) {
        step(outer.path(), one);
    }
    outer
}

/// The status, the index, the files, and what the newest stash has in its three trees.
fn state(dir: &Path) -> Vec<String> {
    let mut all: Vec<String> = [
        &["status", "--porcelain", "--ignored"][..],
        &["ls-files", "-s"],
        &["stash", "list", "--format=%gd"],
        &["ls-tree", "-r", "stash@{0}"],
        &["ls-tree", "-r", "stash@{0}^2"],
        &["ls-tree", "-r", "stash@{0}^3"],
    ]
    .map(|args| run("git", dir, args).1)
    .to_vec();
    for name in ["a", "b", "b2", "d/f", "n", "u"] {
        all.push(format!(
            "{name}: {:?}",
            fs::read_to_string(dir.join(name)).ok()
        ));
    }
    all
}

const EDITED: &[&str] = &["rm -q --cached b", "write b precious"];
const PLAIN: &[&str] = &["rm -q --cached b"];
const IGNORED: &[&str] = &[
    "write .git/info/exclude b",
    "rm -q --cached b",
    "write b precious",
];
const RENAMED: &[&str] = &["mv b b2", "write b precious"];
const BELOW: &[&str] = &["rm -q --cached d/f", "write d/f precious", "write a edited"];
const NEW_AND_GONE: &[&str] = &["write n new", "add n", "delete n"];

/// Every way to make the stash records the same trees and leaves the same work tree as git.
#[test]
fn the_stash_has_the_file_as_it_is() {
    for steps in [EDITED, PLAIN, IGNORED, RENAMED, BELOW, NEW_AND_GONE] {
        for args in [
            &["stash"][..],
            &["stash", "-u"],
            &["stash", "-a"],
            &["stash", "-k"],
            &["stash", "push", "--", "a"],
        ] {
            let [theirs, ours] = ["git", ARKS].map(|program| {
                let outer = repository(steps);
                let (code, _, _) = run(program, outer.path(), args);
                (code, state(outer.path()))
            });
            assert_eq!(theirs, ours, "{steps:?} {args:?}");
        }
    }
}

/// `pop` brings the content back.
#[test]
fn pop_brings_the_file_back() {
    for steps in [EDITED, PLAIN, IGNORED, RENAMED, BELOW, NEW_AND_GONE] {
        for pop in [
            &["stash", "pop"][..],
            &["stash", "pop", "--index"],
            &["stash", "apply"],
        ] {
            let [theirs, ours] = ["git", ARKS].map(|program| {
                let outer = repository(steps);
                assert_eq!(run(program, outer.path(), &["stash"]).0, Some(0));
                let (code, _, _) = run(program, outer.path(), pop);
                (code, state(outer.path()))
            });
            assert_eq!(theirs, ours, "{steps:?} {pop:?}");
        }
    }
}

/// The content of `b` in the commit that the file `note` names.
fn set_aside(dir: &Path, note: &str) -> String {
    let id = fs::read_to_string(dir.join(".git").join(note)).unwrap_or_default();
    run("git", dir, &["show", &format!("{}:b", id.trim())]).1
}

const STARTS: &[(&[&str], &str)] = &[
    (&["rebase", "--autostash", "up"], "rebase-merge/autostash"),
    (
        &["-c", "rebase.autoStash=true", "rebase", "up"],
        "rebase-merge/autostash",
    ),
    (
        &["rebase", "--apply", "--autostash", "up"],
        "rebase-apply/autostash",
    ),
    (&["merge", "--autostash", "up"], "MERGE_AUTOSTASH"),
    (
        &["pull", "-q", "--rebase", "--autostash", ".", "up"],
        "rebase-merge/autostash",
    ),
    (
        &["pull", "-q", "--no-rebase", "--autostash", ".", "up"],
        "MERGE_AUTOSTASH",
    ),
];

/// `--autostash` refuses to write over the file, changes nothing and leaves the commit.
#[test]
fn autostash_refuses_to_write_over_the_file() {
    for steps in [EDITED, PLAIN, RENAMED, BELOW] {
        for (args, note) in STARTS {
            let [theirs, ours] = ["git", ARKS].map(|program| {
                let outer = repository(steps);
                let dir = outer.path();
                let (code, _, err) = run(program, dir, args);
                let head = run("git", dir, &["log", "--format=%s"]).1;
                (code, err, set_aside(dir, note), head, state(dir))
            });
            assert_eq!(theirs.0, Some(128), "{steps:?} {args:?}: {}", theirs.1);
            assert_eq!(theirs, ours, "{steps:?} {args:?}");
        }
    }
}

/// An ignored file gives way, and its content comes back.
#[test]
fn autostash_brings_an_ignored_file_back() {
    for (args, _) in STARTS {
        let [theirs, ours] = ["git", ARKS].map(|program| {
            let outer = repository(IGNORED);
            let (code, _, _) = run(program, outer.path(), args);
            (code, state(outer.path()))
        });
        assert_eq!(theirs, ours, "{args:?}");
    }
}

/// The commit of a command that did not start becomes an entry with `--quit`; there is nothing
/// to go back to.
#[test]
fn the_ends_of_a_command_that_did_not_start() {
    for (start, end) in [
        (&["rebase", "--merge"][..], "--quit"),
        (&["rebase", "--merge"], "--abort"),
        (&["rebase", "--apply"], "--quit"),
        (&["rebase", "--apply"], "--abort"),
        (&["merge"], "--quit"),
    ] {
        let [theirs, ours] = ["git", ARKS].map(|program| {
            let outer = repository(EDITED);
            let dir = outer.path();
            let args = [start, &["--autostash", "up"]].concat();
            assert_eq!(run(program, dir, &args).0, Some(128));
            let (code, _, err) = run(program, dir, &[start[0], end]);
            (code, err, state(dir))
        });
        assert_eq!(theirs, ours, "{start:?} {end}");
    }
}
