//! `commit --dry-run` leaves the index alone, as stock git does.
//!
//! Skipped when `git` is not on PATH.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("XDG_CONFIG_HOME", dir.join("no-such-dir"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Dry Tester")
        .env("GIT_AUTHOR_EMAIL", "dry@example.com")
        .env("GIT_COMMITTER_NAME", "Dry Tester")
        .env("GIT_COMMITTER_EMAIL", "dry@example.com")
        .output()
        .expect("spawn")
}

/// `f` is changed and not staged, `g` is changed and staged.
fn changed() -> TempDir {
    let dir = TempDir::new().unwrap();
    let git = |args: &[&str]| assert!(run("git", dir.path(), args).status.success(), "{args:?}");
    git(&["init", "-q", "-b", "main", "."]);
    git(&["config", "core.autocrlf", "false"]);
    for name in ["f", "g"] {
        fs::write(dir.path().join(name), "one\n").unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "one"]);
    for name in ["f", "g"] {
        fs::write(dir.path().join(name), "two, longer\n").unwrap();
    }
    git(&["add", "g"]);
    dir
}

/// Exit code, output, whether the index holds the same bytes as before, and
/// the names in the repository that speak of an index.
fn outcome(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String, bool, Vec<String>) {
    let index = dir.join(".git/index");
    let before = fs::read(&index).ok();
    let out = run(program, dir, args);
    let mut names: Vec<String> = fs::read_dir(dir.join(".git"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("index"))
        .collect();
    names.sort();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).replace('\r', ""),
        fs::read(&index).ok() == before,
        names,
    )
}

#[test]
fn a_dry_run_leaves_the_index_as_git_does() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let commands: &[&[&str]] = &[
        &["commit", "--dry-run", "-m", "c"],
        &["commit", "--dry-run", "-i", "-m", "c", "f"],
        &["commit", "--dry-run", "-a", "-m", "c"],
        &["commit", "--dry-run", "-m", "c", "f"],
        &["commit", "--short", "-a", "-m", "c"],
        &["commit", "--porcelain", "-m", "c", "f"],
    ];
    let mut wrong = Vec::new();
    for args in commands {
        for state in ["index", "no index", "locked"] {
            // Later versions of git refuse `-i` with a path the index lacks.
            if state == "no index" && args.contains(&"-i") {
                continue;
            }
            let seen = ["git", ARKS].map(|program| {
                let dir = changed();
                let index = dir.path().join(".git/index");
                match state {
                    "no index" => fs::remove_file(&index).unwrap(),
                    "locked" => fs::write(dir.path().join(".git/index.lock"), "").unwrap(),
                    _ => {}
                }
                outcome(program, dir.path(), args)
            });
            // A dry run that stages nothing may bring the times in the index
            // up to date, and makes the file when it is missing.
            let stages = args.len() > 4 || args[1] != "--dry-run";
            let [git, arks] = &seen;
            let same = (git.0, &git.1, &git.3) == (arks.0, &arks.1, &arks.3);
            if !same || (stages && !(git.2 && arks.2)) {
                wrong.push(format!(
                    "{args:?}, {state}: git {:?}, arks {:?}",
                    seen[0], seen[1]
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
