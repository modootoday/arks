//! `config` works on the repository that `GIT_DIR` or `--git-dir` names, not on the one around
//! the current directory. Every row runs with stock Git too, on a copy of its own.
//! Cite: <https://git-scm.com/docs/git#Documentation/git.txt---git-dirltpathgt>,
//! <https://git-scm.com/docs/git-config#FILES>.

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Exit code and standard output, with `root` written as `ROOT`.
fn run(program: &str, root: &Path, dir: &str, env: &[&str], args: &[&str]) -> (i32, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    let place = |text: &str| text.replace("ROOT", &root.to_string_lossy());
    for pair in env {
        let (name, value) = pair.split_once('=').unwrap();
        command.env(name, place(value));
    }
    let out = command
        .args(args.iter().map(|arg| place(arg)))
        .current_dir(root.join(dir))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("global"))
        .env("GIT_EDITOR", "echo [w] >>")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).replace(&*root.to_string_lossy(), "ROOT");
    (out.status.code().unwrap_or(-1), text)
}

/// Repositories `a` and `b`, each with its own name in `my.name`, a linked work tree `l` of `b`,
/// and `none`, which is in no repository.
fn setup() -> TempDir {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    std::fs::write(root.join("global"), "[g]\n\tk = global\n").unwrap();
    std::fs::write(root.join("other"), "[o]\n\tk = other\n").unwrap();
    std::fs::create_dir(root.join("none")).unwrap();
    for name in ["a", "b"] {
        std::fs::create_dir_all(root.join(name).join("sub")).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "my.name", name],
            &["config", "extensions.worktreeConfig", "true"],
            &[
                "-c",
                "maintenance.auto=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "one",
            ],
        ] {
            assert_eq!(run("git", root, name, &[], args).0, 0, "git {args:?}");
        }
    }
    let add = ["worktree", "add", "-q", "../l"];
    assert_eq!(run("git", root, "b", &[], &add).0, 0);
    temp
}

/// The files that hold settings, with their text.
fn settings(root: &Path) -> Vec<(PathBuf, String)> {
    [
        "global",
        "other",
        "a/.git/config",
        "a/.git/config.worktree",
        "b/.git/config",
        "b/.git/config.worktree",
        "b/.git/worktrees/l/config",
        "b/.git/worktrees/l/config.worktree",
    ]
    .iter()
    .map(|name| {
        let text = std::fs::read_to_string(root.join(name)).unwrap_or_default();
        (PathBuf::from(name), text)
    })
    .collect()
}

/// A place to run in, the environment, and options before `config`.
type Named = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

const NAMED: &[Named] = &[
    ("a", &["GIT_DIR=../b/.git"], &[]),
    ("a", &["GIT_DIR=ROOT/b/.git"], &[]),
    ("a", &[], &["--git-dir=../b/.git"]),
    ("a", &["GIT_DIR=.git"], &["--git-dir=ROOT/b/.git"]),
    ("a/sub", &["GIT_DIR=../../b/.git"], &[]),
    ("none", &["GIT_DIR=../b/.git"], &[]),
    ("a", &["GIT_DIR=../b/.git/worktrees/l"], &[]),
    (
        "a",
        &[
            "GIT_DIR=../b/.git/worktrees/l",
            "GIT_COMMON_DIR=ROOT/b/.git",
        ],
        &[],
    ),
    (
        "a",
        &["GIT_DIR=../b/.git/worktrees/l", "GIT_COMMON_DIR=../b/.git"],
        &[],
    ),
    (
        "a/sub",
        &[
            "GIT_DIR=../../b/.git/worktrees/l",
            "GIT_COMMON_DIR=../../b/.git",
        ],
        &[],
    ),
];

const FORMS: &[&[&str]] = &[
    &["--get", "my.name"],
    &["--list"],
    &["w.k", "1"],
    &["--unset", "my.name"],
    &["--edit"],
    &["--local", "w.k", "1"],
    &["--worktree", "w.k", "1"],
    &["--file", "ROOT/other", "w.k", "1"],
    &["--global", "w.k", "1"],
];

#[test]
fn config_takes_the_repository_that_is_named() {
    for (dir, env, options) in NAMED {
        for form in FORMS {
            let args = [options, &["config"][..], form].concat();
            let [want, got] = ["git", ARKS].map(|program| {
                let temp = setup();
                let result = run(program, temp.path(), dir, env, &args);
                (result, settings(temp.path()))
            });
            assert_eq!(got, want, "in {dir} with {env:?}: {args:?}");
            let around = |all: &[(PathBuf, String)]| all[2].1.contains("[w]");
            assert!(!around(&got.1), "written into the repository around {dir}");
        }
    }
}

/// A relative `GIT_COMMON_DIR` counts from the current directory: in a linked work tree, with
/// `-C`, and beside `GIT_DIR` from below another repository.
/// With an empty one there is no repository.
#[test]
fn a_relative_common_directory_counts_from_the_current_directory() {
    const BELOW: &[&str] = &[
        "GIT_DIR=../../b/.git/worktrees/l",
        "GIT_COMMON_DIR=../../b/.git",
    ];
    let places: &[Named] = &[
        ("l", &["GIT_COMMON_DIR=../b/.git"], &[]),
        ("l", &["GIT_COMMON_DIR=ROOT/b/.git"], &[]),
        ("none", &["GIT_COMMON_DIR=../b/.git"], &["-C", "../l"]),
        ("a/sub", BELOW, &[]),
        ("a", &["GIT_COMMON_DIR="], &[]),
        ("a/sub", &["GIT_COMMON_DIR="], &[]),
        ("a/.git", &["GIT_COMMON_DIR="], &[]),
        ("l", &["GIT_COMMON_DIR="], &[]),
    ];
    let commands: &[&[&str]] = &[
        &["status", "--short"],
        &["log", "-1", "--format=%s"],
        &["commit", "-q", "--allow-empty", "-m", "two"],
        &["config", "--local", "w.k", "1"],
        &["config", "--global", "--list"],
        &["config", "--file", "ROOT/other", "--list"],
    ];
    for (dir, env, options) in places {
        for command in commands {
            let args = [*options, *command].concat();
            let [want, got] = ["git", ARKS].map(|program| {
                let temp = setup();
                let root = temp.path();
                let result = run(program, root, dir, env, &args);
                let heads = ["b", "l"].map(|at| run("git", root, at, &[], &["log", "--format=%s"]));
                (result, heads, settings(root))
            });
            assert_eq!(got, want, "in {dir} with {env:?}: {args:?}");
        }
    }
}

/// A relative `GIT_COMMON_DIR` that names another repository: nothing is written there. git
/// ends these commands with 128 too, and goes on with the files that the user names.
#[test]
fn a_relative_common_directory_of_another_repository_is_refused() {
    let commands: &[&[&str]] = &[
        &["log", "-1", "--format=%s"],
        &["commit", "-q", "--allow-empty", "-m", "two"],
        &["branch", "new"],
        &["tag", "new"],
        &["config", "--global", "w.k", "1"],
        &["config", "--file", "ROOT/other", "--list"],
    ];
    for dir in ["a", "l"] {
        let other = if dir == "a" { "b" } else { "a" };
        let env = format!("GIT_COMMON_DIR=../{other}/.git");
        for command in commands {
            let [want, got] = ["git", ARKS].map(|program| {
                let temp = setup();
                let root = temp.path();
                // `setup` makes the same commit in both; here each has one of its own.
                for at in [dir, other] {
                    let commit = ["commit", "-q", "--allow-empty", "-m", at];
                    assert_eq!(run("git", root, at, &[], &commit).0, 0);
                }
                let result = run(program, root, dir, &[&env], command);
                let refs = ["a", "b"].map(|at| run("git", root, at, &[], &["show-ref"]));
                (result, refs, settings(root))
            });
            assert_eq!(got, want, "in {dir} with {env}: {command:?}");
        }
    }
}
