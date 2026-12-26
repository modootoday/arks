//! The directories that `am`, `cherry-pick` and `rebase --apply` empty go, as with git.
//!
//! git keeps one that holds something else, and the one that the command was started in.
//! Primary: <https://git-scm.com/docs/git-am>, <https://git-scm.com/docs/git-cherry-pick>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, place: &Path, args: &[&str]) -> String {
    let mut command = Command::new(program);
    command.args(args).current_dir(place);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "a");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    let out = command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", place.join("no-config"))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{program} {args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

/// `side` deletes the only files of `x/y` and `z`; `main` has one empty commit more.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    run("git", root, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(root.join("x/y")).unwrap();
    fs::create_dir(root.join("z")).unwrap();
    for file in ["x/y/n", "z/f", "o"] {
        fs::write(root.join(file), format!("{file}\n")).unwrap();
    }
    run("git", root, &["add", "x", "z", "o"]);
    run("git", root, &["commit", "-qm", "base"]);
    run("git", root, &["checkout", "-q", "-b", "side"]);
    run("git", root, &["rm", "-q", "x/y/n", "z/f"]);
    run("git", root, &["commit", "-qm", "two"]);
    let patch = run("git", root, &["format-patch", "-1", "--stdout"]);
    fs::write(root.join(".git/p.patch"), patch).unwrap();
    run("git", root, &["checkout", "-q", "main"]);
    run("git", root, &["commit", "-q", "--allow-empty", "-m", "up"]);
    dir
}

/// Which of `x`, `x/y` and `z` are there after `args`, run by `program` in `place`.
fn left(program: &str, place: &str, extra: Option<&str>, args: &[&str]) -> Vec<&'static str> {
    let dir = repository();
    let root = dir.path();
    if args[0] == "rebase" {
        run("git", root, &["checkout", "-q", "side"]);
        fs::create_dir_all(root.join("x/y")).unwrap();
    }
    if let Some(file) = extra {
        fs::write(root.join(file), "mine\n").unwrap();
    }
    let patch = root.join(".git/p.patch");
    let mut args = args.to_vec();
    if args[0] == "am" {
        args.push(patch.to_str().unwrap());
    }
    run(program, &root.join(place), &args);
    let mut names = vec!["x", "x/y", "z"];
    names.retain(|name| root.join(name).is_dir());
    names
}

#[test]
fn emptied_directories_go() {
    for args in [&["am"][..], &["am", "-3"], &["cherry-pick", "side"]] {
        for (place, extra, expected) in [
            (".", None, vec![]),
            ("x", None, vec!["x"]),
            ("x/y", None, vec!["x", "x/y"]),
            (".", Some("x/y/mine"), vec!["x", "x/y"]),
        ] {
            for program in ["git", ARKS] {
                let found = left(program, place, extra, args);
                assert_eq!(found, expected, "{program} {args:?} in {place}");
            }
        }
    }
    for program in ["git", ARKS] {
        let found = left(program, ".", None, &["rebase", "--apply", "main"]);
        assert!(found.is_empty(), "{program}: {found:?}");
    }
}
