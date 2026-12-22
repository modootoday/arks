//! `clean` and `mv` delete what stock git deletes and nothing else (#1236).
//!
//! Each case is built twice with stock git, once for git and once for arks,
//! inside the test's own temporary directory; the exit code, the printed
//! lines and every remaining file are then compared. Skipped when `git` is
//! not on PATH.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// `program` (git or arks) in `dir`, away from the user's configuration.
fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(dir);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("XDG_CONFIG_HOME", dir.join("no-such-dir"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Clean Tester")
        .env("GIT_AUTHOR_EMAIL", "clean@example.com")
        .env("GIT_COMMITTER_NAME", "Clean Tester")
        .env("GIT_COMMITTER_EMAIL", "clean@example.com")
        .output()
        .expect("spawn")
}

fn git(dir: &Path, args: &[&str]) {
    let out = run("git", dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn commit_all(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "files"]);
}

/// A repository with one commit at `root/rel`.
fn repository(root: &Path, rel: &str) {
    let dir = root.join(rel);
    fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main", "."]);
    write(&dir, "inner", &format!("work in {rel}\n"));
    commit_all(&dir);
}

/// Every file and directory below `root`, with file contents; the inside of
/// the outer `.git` is left out and that of nested ones is listed by name.
fn tree(root: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if rel == ".git" {
                continue;
            }
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                out.insert(format!("{rel}/"));
                if !rel.contains(".git/objects") {
                    walk(root, &path, out);
                }
            } else if meta.is_file() && !rel.contains(".git/") {
                let text = fs::read_to_string(&path).unwrap_or_default();
                let text = if rel.ends_with("/.git") { "" } else { &text };
                out.insert(format!("{rel}: {text}"));
            } else {
                out.insert(rel);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

/// The state after a command: exit code, printed lines (in any order, as the
/// order below one directory is that of the file system) and files.
#[derive(Debug, PartialEq, Eq)]
struct After {
    code: Option<i32>,
    lines: BTreeSet<String>,
    files: BTreeSet<String>,
}

fn after(program: &str, setup: &dyn Fn(&Path), sub: &str, args: &[&str]) -> After {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().join("r");
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main", "."]);
    write(&root, "a", "tracked\n");
    write(&root, "d/t", "tracked\n");
    write(&root, ".gitignore", "*.log\nbuild/\n");
    commit_all(&root);
    setup(&root);
    let out = run(program, &root.join(sub), args);
    let mut lines = BTreeSet::new();
    for stream in [&out.stdout, &out.stderr] {
        lines.extend(String::from_utf8_lossy(stream).lines().map(str::to_string));
    }
    After {
        code: out.status.code(),
        lines,
        files: tree(&root),
    }
}

/// Run `args` in `sub` with git and with arks and compare; returns the files
/// that are left.
fn same_as_git_in(sub: &str, setup: &dyn Fn(&Path), args: &[&str]) -> BTreeSet<String> {
    let expected = after("git", setup, sub, args);
    let got = after(env!("CARGO_BIN_EXE_arks"), setup, sub, args);
    assert_eq!(
        got, expected,
        "{args:?} in '{sub}' (left: arks, right: git)"
    );
    got.files
}

fn same_as_git(setup: &dyn Fn(&Path), args: &[&str]) -> BTreeSet<String> {
    same_as_git_in("", setup, args)
}

fn has(files: &BTreeSet<String>, prefix: &str) -> bool {
    files.iter().any(|f| f.starts_with(prefix))
}

#[test]
fn clean_skips_nested_repositories() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "x/plain", "plain\n");
        repository(r, "x/sub");
        repository(r, "x/deep/er/sub");
        write(r, "x/deep/plain", "plain\n");
    };
    for args in [
        &["clean", "-fd"][..],
        &["clean", "-fdx"],
        &["clean", "-fdq"],
        &["clean", "-nd"],
        &["clean", "-ndq"],
        &["clean", "-fd", "x"],
        &["clean", "-fdx", "x"],
    ] {
        let left = same_as_git(&setup, args);
        assert!(has(&left, "x/sub/inner"), "{args:?}: {left:?}");
        assert!(has(&left, "x/sub/.git/HEAD"), "{args:?}: {left:?}");
        assert!(has(&left, "x/deep/er/sub/inner"), "{args:?}: {left:?}");
    }
    let left = same_as_git(&setup, &["clean", "-ffd"]);
    assert!(!has(&left, "x/"), "{left:?}");
}

#[test]
fn clean_skips_linked_worktrees() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        git(r, &["worktree", "add", "-q", "x/wt"]);
        write(r, "x/wt/a", "edited\n");
        write(r, "x/plain", "plain\n");
    };
    for args in [
        &["clean", "-fd"][..],
        &["clean", "-fdx"],
        &["clean", "-fd", "x"],
    ] {
        let left = same_as_git(&setup, args);
        assert!(left.contains("x/wt/a: edited\n"), "{args:?}: {left:?}");
        assert!(!has(&left, "x/plain"), "{args:?}: {left:?}");
    }
}

#[test]
fn clean_removes_directories_whose_dot_git_is_no_repository() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        fs::create_dir_all(r.join("empty/.git")).unwrap();
        write(r, "broken/.git/config", "[core]\n");
        write(r, "file/.git", "gitdir: no/such/place\n");
        write(r, "text/.git", "text\n");
    };
    let left = same_as_git(&setup, &["clean", "-fd"]);
    assert!(!has(&left, "empty/") && !has(&left, "file/"), "{left:?}");
}
