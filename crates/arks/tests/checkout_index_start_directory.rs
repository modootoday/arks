//! `checkout-index --all` writes what is below the directory it was started
//! in, and `--prefix` goes before the path from the top of the work tree.
//!
//! Cite: <https://git-scm.com/docs/git-checkout-index> (`--all`, `--prefix`).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const FILES: [&str; 5] = ["f", "d/g", "d/below/x", "dz", "d2/y"];

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// Every file is in the index as `stored` and holds `mine` in the work tree.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "core.autocrlf", "false"]);
    std::fs::create_dir_all(root.join("d").join("below")).unwrap();
    std::fs::create_dir(root.join("d").join("empty")).unwrap();
    std::fs::create_dir(root.join("d2")).unwrap();
    for file in FILES {
        std::fs::write(root.join(file), "stored\n").unwrap();
    }
    git(root, &["add", "f", "d", "dz", "d2"]);
    for file in FILES {
        std::fs::write(root.join(file), "mine, and longer\n").unwrap();
    }
    dir
}

/// The path of every file below `dir` with its text, without `.git`.
fn files(root: &Path, dir: &Path, found: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.ends_with(".git") {
            continue;
        }
        if path.is_dir() {
            files(root, &path, found);
        } else {
            let name = path.strip_prefix(root).unwrap().to_string_lossy();
            let text = std::fs::read_to_string(&path).unwrap();
            found.insert(name.replace('\\', "/"), text);
        }
    }
}

/// Run in `start`; the exit code and every file afterwards, the same in git.
fn after(start: &str, args: &[&str]) -> BTreeMap<String, String> {
    let seen = |program| {
        let dir = repository();
        let args: Vec<&str> = ["checkout-index"].iter().chain(args).copied().collect();
        let out = run(program, &dir.path().join(start), &args);
        let mut found = BTreeMap::new();
        files(dir.path(), dir.path(), &mut found);
        (out.status.code(), found)
    };
    let ours = seen(ARKS);
    assert_eq!(ours, seen("git"), "{args:?} in {start:?}");
    ours.1
}

#[test]
fn all_is_what_is_below_the_start_directory() {
    for (start, written) in [
        ("", &FILES[..]),
        ("d", &["d/g", "d/below/x"]),
        ("d/below", &["d/below/x"]),
        ("d/empty", &[]),
    ] {
        let found = after(start, &["-f", "-a"]);
        for file in FILES {
            let stored = found[file] == "stored\n";
            assert_eq!(stored, written.contains(&file), "{file} from {start:?}");
        }
        after(start, &["-a", "-q"]);
        after(start, &["-f", "-u", "-a"]);
    }
}

#[test]
fn the_prefix_goes_before_the_path_from_the_top() {
    let found = after("d", &["--prefix=out/", "-a"]);
    assert!(found.contains_key("out/d/g"), "{found:?}");
    assert!(!found.contains_key("out/f"), "{found:?}");
    for start in ["", "d", "d/empty"] {
        for prefix in ["--prefix=out/", "--prefix=pre-", "--prefix=a/b/"] {
            after(start, &[prefix, "-a"]);
        }
    }
    after("d", &["--prefix=out/", "g", "../f"]);
    // `d2` has files. Nothing is to be written there, so they are not in the way.
    after("d/empty", &["--prefix=d2/", "-a"]);
    after("d/below", &["--prefix=d2/", "-n", "-a"]);
    after("d", &["--prefix=d2/", "none"]);
}

#[test]
fn a_path_outside_of_the_work_tree_writes_nothing() {
    for args in [&["-f", "../d/g"][..], &["-f", "f", "../f"]] {
        let found = after("", args);
        assert_eq!(found["d/g"], "mine, and longer\n", "{args:?}");
    }
    after("d", &["-f", "../../f"]);
}

#[test]
fn a_stage_that_no_path_has_writes_nothing() {
    for start in ["", "d"] {
        let found = after(start, &["-f", "-a", "--stage=2"]);
        assert_eq!(found["d/g"], "mine, and longer\n");
    }
}

#[test]
fn a_temporary_file_is_at_the_top_and_its_path_from_the_start() {
    for start in ["", "d", "d/below"] {
        let seen = |program| {
            let dir = repository();
            let place = dir.path().join(start);
            let out = run(program, &place, &["checkout-index", "--temp", "-a"]);
            assert!(out.status.success(), "{program} in {start:?}: {out:?}");
            let text = String::from_utf8(out.stdout).unwrap();
            let paths: Vec<String> = text
                .lines()
                .map(|line| {
                    let (temporary, path) = line.split_once('\t').unwrap();
                    assert!(dir.path().join(temporary).is_file(), "{line} in {start:?}");
                    path.to_string()
                })
                .collect();
            paths
        };
        assert_eq!(seen(ARKS), seen("git"), "in {start:?}");
    }
}
