//! An untracked repository in the work tree is one path; no command goes into it (#1455).
//!
//! Each case is built twice with stock git, once for git and once for arks, inside the
//! test's own temporary directory. The status, the output, the index, the files that are
//! left and the stash are then compared. Skipped when `git` is not on PATH.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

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
        .env("ARKS_PERSONALITY", "git");
    for who in ["AUTHOR", "COMMITTER"] {
        cmd.env(format!("GIT_{who}_NAME"), "t")
            .env(format!("GIT_{who}_EMAIL"), "t@example.com")
            .env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    cmd.output().expect("spawn")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn repository(dir: &Path, with_commit: bool) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main", "."]);
    if with_commit {
        write(dir, "in", "in\n");
        git(dir, &["add", "in"]);
        git(dir, &["commit", "-q", "-m", "in"]);
    }
    write(dir, "own", "word\n");
    write(dir, "deep/f", "word\n");
}

/// The places and kinds of the repository.
const LAYOUTS: &[&str] = &[
    "commit",
    "no commit",
    "worktree",
    "below untracked",
    "below tracked",
    "ignored",
    "tracked inside",
    "not a repository",
    "gitdir of nothing",
    "bare",
];

fn prepare(root: &Path, layout: &str) {
    git(root, &["init", "-q", "-b", "main", "."]);
    write(root, "a", "1\n");
    write(root, "t/f", "1\n");
    git(root, &["add", "a", "t"]);
    git(root, &["commit", "-q", "-m", "1"]);
    write(root, "a", "2\n");
    write(root, "z", "word\n");
    match layout {
        "commit" => repository(&root.join("n"), true),
        "no commit" => repository(&root.join("n"), false),
        "worktree" => {
            git(root, &["worktree", "add", "-q", "--detach", "n"]);
            write(root, "n/own", "word\n");
        }
        "below untracked" => {
            write(root, "u/f", "word\n");
            repository(&root.join("u/n"), true);
        }
        "below tracked" => repository(&root.join("t/n"), true),
        "ignored" => {
            write(root, ".gitignore", "n\n");
            repository(&root.join("n"), true);
        }
        "tracked inside" => {
            write(root, "n/t", "1\n");
            git(root, &["add", "n/t"]);
            git(root, &["commit", "-q", "-m", "t"]);
            repository(&root.join("n"), true);
        }
        "not a repository" => {
            write(root, "n/own", "word\n");
            write(root, "n/.git/HEAD", "word\n");
        }
        "gitdir of nothing" => {
            write(root, "n/own", "word\n");
            write(root, "n/.git", "gitdir: none\n");
        }
        "bare" => {
            git(root, &["init", "-q", "--bare", "n"]);
            fs::create_dir_all(root.join("e/e")).unwrap();
        }
        other => panic!("{other}"),
    }
}

fn files(dir: &Path, below: &str, out: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = format!("{below}{}", entry.file_name().to_string_lossy());
        if entry.file_name() == ".git" {
            out.push(name);
        } else if entry.path().is_dir() {
            out.push(format!("{name}/"));
            files(&entry.path(), &format!("{name}/"), out);
        } else {
            out.push(format!(
                "{name}={}",
                fs::read_to_string(entry.path()).unwrap()
            ));
        }
    }
}

/// What `program` prints and leaves. Hints are advice, with another text for each program.
fn after(program: &str, layout: &str, args: &[&str]) -> Vec<String> {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    prepare(root, layout);
    let out = run(program, root, args);
    let mut seen = vec![format!("status {:?}", out.status.code())];
    seen.extend(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(String::from),
    );
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    seen.extend(
        err.lines()
            .filter(|l| !l.starts_with("hint:") && !l.contains("unable to index file"))
            .map(|l| format!("err {l}")),
    );
    seen.push(git(root, &["ls-files", "-s"]));
    let mut left = Vec::new();
    files(root, "", &mut left);
    left.sort();
    seen.extend(left);
    let stash = run("git", root, &["ls-tree", "-r", "--name-only", "stash^3"]);
    seen.push(format!("stash {}", String::from_utf8_lossy(&stash.stdout)));
    seen
}

fn same_as_git(commands: &[&[&str]]) {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skip: no git");
        return;
    }
    let mut wrong = String::new();
    for layout in LAYOUTS {
        for args in commands {
            let want = after("git", layout, args);
            let got = after(ARKS, layout, args);
            if want != got {
                wrong += &format!("[{layout}] {args:?}\n  git  {want:?}\n  arks {got:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn listings_name_the_repository_and_not_its_files() {
    same_as_git(&[
        &["ls-files", "-o"],
        &["ls-files", "-o", "--exclude-standard"],
        &["ls-files", "-o", "--directory"],
        &["ls-files", "-o", "-i", "--exclude-standard"],
        &["ls-files", "-o", "n"],
        &["ls-files", "-o", "u"],
        &["status", "--porcelain"],
        &["status", "--porcelain", "-uall"],
        &["status", "--porcelain", "-uall", "--ignored"],
    ]);
}

#[test]
fn grep_does_not_search_the_repository() {
    same_as_git(&[
        &["grep", "-l", "--untracked", "word"],
        &["grep", "-l", "--untracked", "--no-exclude-standard", "word"],
    ]);
}

#[test]
fn stash_leaves_the_repository_in_place() {
    same_as_git(&[
        &["stash", "-q", "-u"],
        &["stash", "-u"],
        &["stash", "-a"],
        &["stash", "push", "-q", "-u", "--", "a", "z"],
    ]);
}

#[test]
fn add_records_the_commit_or_nothing() {
    same_as_git(&[
        &["add", "."],
        &["add", "-A"],
        &["add", "-n", "."],
        &["add", "-v", "."],
        &["add", "--no-warn-embedded-repo", "."],
        &["add", "-f", "."],
        &["add", "-N", "."],
        &["add", "--ignore-errors", "."],
        &["add", "-u"],
        &["add", "t"],
        &["commit", "-q", "-a", "-m", "all"],
    ]);
}

/// Naming the repository or a file in it. The layouts without `n` have no such path.
#[test]
fn add_of_the_repository_by_name() {
    same_as_git(&[
        &["add", "n"],
        &["add", "n/"],
        &["add", "n/own"],
        &["add", "a", "n/own"],
        &["add", "-f", "n"],
        &["add", "-f", "n/own"],
        &["add", "n/none"],
        &["add", "-A", "n"],
        &["add", "n/deep"],
        &["add", "u/n"],
        &["add", "t/n"],
    ]);
}

/// Every command also with `z` alone, so that a repository is the only thing left out.
#[test]
fn stash_with_nothing_but_the_repository() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let of = |program: &str| {
        let tmp = TempDir::new().unwrap();
        prepare(tmp.path(), "commit");
        write(tmp.path(), "a", "1\n");
        fs::remove_file(tmp.path().join("z")).unwrap();
        let out = run(program, tmp.path(), &["stash", "-u"]);
        let own = tmp.path().join("n/own").exists();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let list = git(tmp.path(), &["stash", "list"]).lines().count();
        (out.status.code(), text, own, list)
    };
    assert_eq!(of("git"), of(ARKS));
}
