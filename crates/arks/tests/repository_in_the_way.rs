//! A repository, or a directory with files, in the place of a tracked file: what is in it stays
//! whole when `reset --hard` or `stash push` cannot write the file.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Room Tester")
        .env("GIT_AUTHOR_EMAIL", "room@example.com")
        .env("GIT_COMMITTER_NAME", "Room Tester")
        .env("GIT_COMMITTER_EMAIL", "room@example.com")
        .output()
        .expect("spawn")
}

/// All paths below `dir`, also those of empty directories.
fn listing(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        found.push(path.display().to_string());
        if path.is_dir() {
            found.extend(listing(&path));
        }
    }
    found.sort();
    found
}

const COMMANDS: [&[&str]; 3] = [
    &["reset", "-q", "--hard"],
    &["stash"],
    &["stash", "push", "--", "m"],
];

/// Run each of `commands` over what `fill` puts into the directory `m`, a tracked file.
fn stays_whole(commands: &[&[&str]], fill: impl Fn(&Path)) {
    for args in commands {
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        fs::create_dir(root).unwrap();
        arks(root, &["init", "-q", "-b", "main", "."]);
        for name in ["m", "y"] {
            fs::write(root.join(name), "one\n").unwrap();
        }
        arks(root, &["add", "."]);
        arks(root, &["commit", "-q", "-m", "one"]);
        fs::write(root.join("y"), "mine\n").unwrap();
        fs::remove_file(root.join("m")).unwrap();
        let place = root.join("m");
        fs::create_dir(&place).unwrap();
        fill(&place);
        let before = listing(&place);
        let out = arks(root, args);
        assert_eq!(out.status.code(), Some(128), "{args:?}: {out:?}");
        assert_eq!(listing(&place), before, "{args:?}");
    }
}

#[test]
fn a_new_repository() {
    stays_whole(&COMMANDS, |m| {
        arks(m, &["init", "-q", "-b", "main", "."]);
        assert!(m.join(".git/refs/heads").is_dir());
    });
}

#[test]
fn a_repository_with_packed_refs() {
    stays_whole(&COMMANDS, |m| {
        arks(m, &["init", "-q", "-b", "main", "."]);
        arks(m, &["commit", "-q", "--allow-empty", "-m", "two"]);
        arks(m, &["pack-refs", "--all"]);
        assert!(m.join(".git/packed-refs").is_file());
    });
}

#[test]
fn a_bare_repository() {
    stays_whole(&COMMANDS, |m| {
        arks(m, &["init", "-q", "--bare", "."]);
        assert!(m.join("HEAD").is_file());
    });
}

#[test]
fn an_empty_directory_beside_a_file() {
    stays_whole(&COMMANDS[2..], |m| {
        fs::create_dir_all(m.join("empty/deep")).unwrap();
        fs::write(m.join("file"), "new\n").unwrap();
    });
}
