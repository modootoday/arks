//! The files of a submodule are not files of the repository around it: `add`, `commit -a`,
//! `clean`, `stash -u`, `checkout-index`, `restore` and `read-tree -u` leave the same trees, index and files behind as stock git.

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-config"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .env("GIT_CONFIG_VALUE_0", "always")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", cwd, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

fn commit(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-qm", text]);
}

/// A repository with the submodules `sub` and `d/deep`.
fn repo(root: &Path) -> PathBuf {
    let source = root.join("source");
    let dir = root.join("repo");
    for new in [&source, &dir] {
        std::fs::create_dir(new).unwrap();
        git(new, &["init", "-q", "-b", "main"]);
    }
    commit(&source, "file", "one");
    commit(&source, "file", "two");
    commit(&dir, "own", "one");
    for path in ["sub", "d/deep"] {
        git(&dir, &["submodule", "add", "-q", "../source", path]);
    }
    git(&dir, &["commit", "-qm", "submodules"]);
    dir
}

/// The state of `sub` before the command under test.
const STATES: [&str; 7] = [
    "clean",
    "other commit",
    "edited",
    "new file",
    "not checked out",
    "gone",
    "without .git",
];

fn prepare(dir: &Path, state: &str) {
    let sub = dir.join("sub");
    match state {
        "other commit" => drop(git(&sub, &["checkout", "-q", "HEAD~1"])),
        "edited" => std::fs::write(sub.join("file"), "edited").unwrap(),
        "new file" => std::fs::write(sub.join("new"), "new").unwrap(),
        "not checked out" => drop(git(dir, &["submodule", "--quiet", "deinit", "-f", "sub"])),
        "gone" => std::fs::remove_dir_all(&sub).unwrap(),
        "without .git" => std::fs::remove_file(sub.join(".git")).unwrap(),
        "a file" => {
            std::fs::remove_dir_all(&sub).unwrap();
            std::fs::write(&sub, "a file").unwrap();
        }
        _ => {}
    }
    std::fs::write(dir.join("own"), "edited").unwrap();
}

/// The exit codes, the tree of `HEAD`, the index, git's status and the files in `sub`.
fn after(program: &str, state: &str, commands: &[&[&str]]) -> Vec<String> {
    let tmp = TempDir::new().unwrap();
    let dir = repo(tmp.path());
    prepare(&dir, state);
    let mut seen: Vec<String> = commands
        .iter()
        .map(|args| format!("{:?}", run(program, &dir, args).0))
        .collect();
    seen.push(git(&dir, &["ls-tree", "-r", "HEAD"]));
    seen.push(git(&dir, &["ls-files", "-s"]));
    seen.push(git(&dir, &["status", "--porcelain"]));
    for path in ["sub", "d/deep"] {
        let mut names: Vec<String> = std::fs::read_dir(dir.join(path))
            .map(|all| {
                all.map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        seen.push(names.join(" "));
    }
    seen
}

fn like_git(commands: &[&[&str]]) {
    like_git_in(&STATES, commands);
}

fn like_git_in(states: &[&str], commands: &[&[&str]]) {
    for state in states {
        assert_eq!(
            after(ARKS, state, commands),
            after("git", state, commands),
            "sub is {state}, {commands:?}"
        );
    }
}

#[test]
fn commit_a_keeps_the_submodules() {
    like_git(&[&["commit", "-qam", "next"]]);
}

#[test]
fn add_records_the_commit_and_not_the_files() {
    let commit = ["commit", "-qm", "next"];
    for args in [
        &["add", "."][..],
        &["add", "-A"],
        &["add", "-u"],
        &["add", "own"],
    ] {
        like_git(&[args, &commit]);
    }
}

#[test]
fn clean_and_stash_leave_the_submodules_in_place() {
    like_git(&[&["clean", "-fd"]]);
    like_git(&[&["clean", "-ffdx"]]);
    like_git(&[&["stash", "push", "-q", "-u"]]);
    like_git(&[&["stash", "push", "-q", "-a"]]);
}

#[test]
fn checkout_index_leaves_the_submodules_in_place() {
    for args in [
        &["checkout-index", "-a", "-f"][..],
        &["checkout-index", "-a"],
        &["checkout-index", "-u", "-f", "sub"],
        &["checkout-index", "-n", "-a", "-f"],
        &["checkout-index", "-a", "--prefix=out/"],
    ] {
        like_git(&[args]);
        like_git_in(&["a file"], &[args]);
    }
}

#[test]
fn restore_and_read_tree_leave_the_submodules_in_place() {
    for args in [
        &["restore", "."][..],
        &["restore", "sub"],
        &["restore", "--staged", "--worktree", "."],
        &["checkout", "--", "."],
        &["checkout", "HEAD", "--", "sub"],
        &["read-tree", "-u", "--reset", "HEAD"],
    ] {
        like_git(&[args]);
        like_git_in(&["a file"], &[args]);
    }
    let staged = &["restore", "--staged", "."][..];
    like_git(&[&["add", "."], staged]);
    let removed = &["rm", "-q", "--cached", "sub"][..];
    like_git(&[removed, &["read-tree", "-m", "-u", "HEAD"]]);
}
