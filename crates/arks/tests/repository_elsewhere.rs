//! End-to-end CLI tests: the git directory is not `.git` at the top of the work tree. The rules
//! of its `info/exclude` and of the file that its `core.excludesFile` names count all the same,
//! and with `.git` in a subdirectory the files beside it belong to the work tree. What is
//! expected comes from runs of git, which each case repeats where git is installed.
//!
//! Primary: <https://git-scm.com/docs/git#Documentation/git.txt---git-dirpath>,
//! <https://git-scm.com/docs/gitignore>, <https://git-scm.com/docs/git-config> (core.worktree).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, vars: &[(&str, &str)], args: &[&str]) -> Output {
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("XDG_CONFIG_HOME", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("LC_ALL", "C")
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

/// What a command that has to succeed prints.
fn ok(program: &str, dir: &Path, vars: &[(&str, &str)], args: &[&str]) -> String {
    let out = run(program, dir, vars, args);
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output().is_ok();
    [Some(ARKS), git.then_some("git")]
        .into_iter()
        .flatten()
        .collect()
}

fn names(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).unwrap();
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Rules for `by-info` and `by-config` in the git directory `git_dir` of the work tree `work`,
/// and three untracked files, of which only `new` has no rule.
fn rules_and_files(root: &Path, git_dir: &Path, work: &Path) {
    fs::create_dir_all(git_dir.join("info")).unwrap();
    fs::write(git_dir.join("info/exclude"), "by-info\n").unwrap();
    fs::write(root.join("rules"), "by-config\n").unwrap();
    let rules = root.join("rules").to_str().unwrap().replace('\\', "/");
    let file = git_dir.join("config");
    let args = ["config", "--file", file.to_str().unwrap()];
    ok(
        ARKS,
        root,
        &[],
        &[&args[..], &["core.excludesFile", &rules]].concat(),
    );
    for name in ["by-info", "by-config", "new"] {
        fs::write(work.join(name), "x\n").unwrap();
    }
}

type Layout = (
    &'static [(&'static str, &'static str)],
    &'static [&'static str],
);

/// `git` is the git directory of the work tree `home` beside it, which has the commit of `kept`.
const APART: [Layout; 5] = [
    (&[], &["--git-dir=../git", "--work-tree=."]),
    (&[], &["--git-dir=../git"]),
    (&[("GIT_DIR", "../git"), ("GIT_WORK_TREE", ".")], &[]),
    (&[("GIT_DIR", "../git")], &[]),
    (&[("GIT_DIR", "../git")], &["--work-tree=."]),
];

fn apart(root: &Path) {
    let work = root.join("home");
    fs::create_dir(&work).unwrap();
    ok(ARKS, root, &[], &["init", "-q", "--bare", "git"]);
    ok(
        ARKS,
        &root.join("git"),
        &[],
        &["config", "core.bare", "false"],
    );
    fs::write(work.join("kept"), "x\n").unwrap();
    let (vars, options) = APART[0];
    for args in [&["add", "kept"][..], &["commit", "-qm", "one"]] {
        ok(ARKS, &work, vars, &[options, args].concat());
    }
    rules_and_files(root, &root.join("git"), &work);
}

#[test]
fn the_ignore_files_of_a_git_directory_elsewhere_count() {
    let ignored = ["by-config", "by-info", "kept"];
    for program in programs() {
        for (vars, options) in APART {
            for (args, printed, left, staged) in [
                (&["clean", "-fdq"][..], "", &ignored[..], "kept\n"),
                (&["stash", "-q", "-u"], "", &ignored, "kept\n"),
                (&["add", "-A"], "", &[], "kept\nnew\n"),
                (&["status", "--porcelain"], "?? new\n", &[], "kept\n"),
                (
                    &["check-ignore", "-v", "by-info"],
                    "../git/info/exclude:1:by-info\tby-info\n",
                    &[],
                    "kept\n",
                ),
            ] {
                let tmp = TempDir::new().unwrap();
                apart(tmp.path());
                let work = tmp.path().join("home");
                let all = [options, args].concat();
                assert_eq!(ok(program, &work, vars, &all), printed, "{program} {all:?}");
                let files = names(&work);
                if left.is_empty() {
                    assert_eq!(files.len(), 4, "{program} {all:?}: {files:?}");
                } else {
                    assert_eq!(files, left, "{program} {all:?}");
                }
                let list = [options, &["ls-files"]].concat();
                assert_eq!(ok(ARKS, &work, vars, &list), staged, "{program} {all:?}");
            }
        }
    }
}

/// The git directory lies in the work tree under a name of its own, and only its own rule
/// keeps it there.
#[test]
fn a_git_directory_that_its_own_rule_names_stays() {
    let options = ["--git-dir=.store", "--work-tree=."];
    for program in programs() {
        for args in [&["clean", "-fdq"][..], &["stash", "-q", "-u"]] {
            let tmp = TempDir::new().unwrap();
            let work = tmp.path();
            ok(ARKS, work, &[], &["init", "-q", "--bare", ".store"]);
            fs::write(work.join("kept"), "x\n").unwrap();
            for args in [&["add", "kept"][..], &["commit", "-qm", "one"]] {
                ok(ARKS, work, &[], &[&options, args].concat());
            }
            fs::create_dir_all(work.join(".store/info")).unwrap();
            fs::write(work.join(".store/info/exclude"), ".store\n").unwrap();
            fs::write(work.join("new"), "x\n").unwrap();
            ok(program, work, &[], &[&options, args].concat());
            assert_eq!(names(work), [".store", "kept"], "{program} {args:?}");
        }
    }
}
