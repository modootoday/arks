//! `reset --keep` gives the index the content of the commit, also where something else was
//! staged, and leaves the files.
//!
//! Primary: <https://git-scm.com/docs/git-reset>, "--keep" and "DISCUSSION". The same commands run
//! with stock git and with arks.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn output(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = output("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `up` changes `k`, has the new file `n` and lacks `d/d`; `main` is checked out.
fn repo(dir: &Path) {
    fs::create_dir_all(dir.join("d")).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "maintenance.auto", "false"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    let put = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
    for (name, text) in [("k", "k\n"), ("x", "x\n"), ("d/d", "d\n")] {
        put(name, text);
    }
    git(dir, &["add", "k", "x", "d/d"]);
    git(dir, &["commit", "-q", "-m", "one"]);
    git(dir, &["checkout", "-q", "-b", "up"]);
    git(dir, &["rm", "-q", "d/d"]);
    put("k", "k two\n");
    put("n", "n\n");
    git(dir, &["add", "k", "n"]);
    git(dir, &["commit", "-q", "-m", "two"]);
    git(dir, &["checkout", "-q", "main"]);
}

/// What is done before the reset, one command for each line: `put <file>` and `drop <file>` for
/// the work tree, all others are commands of git.
fn prepare(dir: &Path, commands: &str) {
    for line in commands.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        match words[..] {
            ["put", file] => fs::write(dir.join(file), "mine, and longer\n").unwrap(),
            ["drop", file] => fs::remove_file(dir.join(file)).unwrap(),
            _ => drop(git(dir, &words)),
        }
    }
}

#[test]
fn the_index_is_that_of_the_commit() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let sparse = "sparse-checkout set --no-cone /* !x";
    // What comes before, and the letter that `ls-files -v` has for `x`.
    let rows = [
        ("put x\nadd x".to_string(), 'H'),
        ("put x".to_string(), 'H'),
        ("put z\nadd z".to_string(), 'H'),
        ("put z\nadd -N z".to_string(), 'H'),
        ("rm -q x".to_string(), 'H'),
        ("rm -q --cached x".to_string(), 'H'),
        ("rm -q --cached x\ndrop x".to_string(), 'H'),
        ("update-index --assume-unchanged x".to_string(), 'h'),
        (
            "put x\nadd x\nupdate-index --assume-unchanged x".to_string(),
            'H',
        ),
        ("update-index --skip-worktree x".to_string(), 'S'),
        (
            "put x\nadd x\nupdate-index --skip-worktree x".to_string(),
            'S',
        ),
        (sparse.to_string(), 'S'),
        (format!("{sparse}\nupdate-index --force-remove x"), 'H'),
    ];
    for (i, (before, letter)) in rows.iter().enumerate() {
        for commit in ["up", "HEAD"] {
            let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
                let dir = outer.path().join(format!("{name}{i}{commit}"));
                repo(&dir);
                prepare(&dir, before);
                let x = fs::read(dir.join("x")).ok();
                let out = output(program, &dir, &["reset", "-q", "--keep", commit]);
                assert!(out.status.success(), "{program} {before:?}: {out:?}");
                assert_eq!(fs::read(dir.join("x")).ok(), x, "{program} {before:?}");
                let staged = git(&dir, &["diff", "--cached", "--name-status", commit]);
                assert_eq!(staged, "", "{program} {before:?} {commit}");
                let marks = git(&dir, &["ls-files", "-v"]);
                let of_x = format!("{letter} x\n");
                assert!(marks.contains(&of_x), "{program} {before:?}: {marks}");
                let unrecorded = git(&dir, &["diff-files", "--name-only"]);
                let status = git(&dir, &["status", "--porcelain"]);
                (marks, unrecorded, status)
            });
            assert_eq!(got, expected, "{before:?} {commit}");
        }
    }
}
