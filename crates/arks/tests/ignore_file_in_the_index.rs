//! End-to-end CLI tests: the rules of a `.gitignore` that the index marks with skip-worktree and
//! that is not in the work tree (#1606). What is expected comes from runs of git, which each case
//! repeats where git is installed.
//!
//! Primary: <https://git-scm.com/docs/gitignore>, <https://git-scm.com/docs/git-update-index>.

use std::fs::{self, File, FileTimes};
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("XDG_CONFIG_HOME", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("LC_ALL", "C")
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) {
    let out = run(ARKS, dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

/// `.gitignore` takes out `*.log` and `d/.gitignore` takes out `*.o`; each has a file to take out.
/// `mark` is given to both, and neither is in the work tree.
fn repository(root: &Path, mark: &str) {
    fs::create_dir_all(root.join("d")).unwrap();
    ok(root, &["init", "-q", "."]);
    for (name, text) in [
        (".gitignore", "*.log\n"),
        ("d/.gitignore", "*.o\n"),
        ("d/t", "t\n"),
    ] {
        let path = root.join(name);
        fs::write(&path, text).unwrap();
        // Older than the index: `add --dry-run` lists a file of the same second (#1613).
        let time = SystemTime::now() - Duration::from_secs(1000);
        let file = File::options().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(time)).unwrap();
    }
    ok(root, &["add", "."]);
    ok(root, &["commit", "-q", "-m", "one"]);
    for name in [".gitignore", "d/.gitignore"] {
        ok(root, &["update-index", mark, name]);
        fs::remove_file(root.join(name)).unwrap();
    }
    for name in ["x.log", "d/y.o", "u"] {
        fs::write(root.join(name), "text\n").unwrap();
    }
}

/// Runs `args` with arks, and with git where there is one, each in a repository of its own, and
/// gives `look` the directory and what the command printed.
fn both(mark: &str, args: &[&str], look: impl Fn(&str, &Path, &str)) {
    for program in [ARKS, "git"] {
        if program == "git" && Command::new("git").arg("--version").output().is_err() {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("r");
        repository(&root, mark);
        let out = run(program, &root, args);
        assert!(out.status.success(), "{program} {args:?}: {out:?}");
        look(program, &root, &String::from_utf8_lossy(&out.stdout));
    }
}

/// Which of the three files are there.
fn left(root: &Path) -> Vec<&'static str> {
    let names = ["d/y.o", "u", "x.log"];
    names
        .into_iter()
        .filter(|name| root.join(name).exists())
        .collect()
}

#[test]
fn clean_leaves_what_the_rules_in_the_index_take_out() {
    both("--skip-worktree", &["clean", "-fdq"], |program, root, _| {
        assert_eq!(left(root), ["d/y.o", "x.log"], "{program}");
    });
    both(
        "--skip-worktree",
        &["clean", "-fdXq"],
        |program, root, _| {
            assert_eq!(left(root), ["u"], "{program}");
        },
    );
    // Without the skip-worktree mark, a file that is gone has no rules.
    both(
        "--assume-unchanged",
        &["clean", "-fdq"],
        |program, root, _| {
            assert_eq!(left(root), [""; 0], "{program}");
        },
    );
}

#[test]
fn stash_leaves_what_the_rules_in_the_index_take_out() {
    both(
        "--skip-worktree",
        &["stash", "push", "-q", "-u"],
        |program, root, _| {
            assert_eq!(left(root), ["d/y.o", "x.log"], "{program}");
        },
    );
}

#[test]
fn the_rules_in_the_index_count_for_the_commands_that_list_files() {
    let rows: [(&[&str], &str); 4] = [
        (&["ls-files", "-o", "--exclude-standard"], "u\n"),
        (
            &["ls-files", "-o", "--exclude-per-directory=.gitignore"],
            "u\n",
        ),
        (&["check-ignore", "x.log", "d/y.o"], "x.log\nd/y.o\n"),
        (&["add", "--dry-run", "--ignore-removal", "."], "add 'u'\n"),
    ];
    for (args, expected) in rows {
        both("--skip-worktree", args, |program, _, printed| {
            assert_eq!(printed, expected, "{program} {args:?}");
        });
    }
}

/// The file in the work tree counts when there is one, whatever the index has.
#[test]
fn a_file_in_the_work_tree_comes_first() {
    for program in [ARKS, "git"] {
        if program == "git" && Command::new("git").arg("--version").output().is_err() {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("r");
        repository(&root, "--skip-worktree");
        fs::write(root.join(".gitignore"), "u\n").unwrap();
        fs::create_dir(root.join("d/.gitignore")).unwrap();
        assert!(run(program, &root, &["clean", "-fdq"]).status.success());
        assert_eq!(left(&root), ["u"], "{program}");
    }
}

/// Rules that cannot be read may protect a file, so the command ends before it does anything. An
/// object that is not there counts as no rules.
#[test]
fn a_damaged_object_ends_the_command() {
    for program in [ARKS, "git"] {
        if program == "git" && Command::new("git").arg("--version").output().is_err() {
            continue;
        }
        for (damaged, args) in [
            (true, &["clean", "-fd"][..]),
            (true, &["clean", "-fdX"]),
            (true, &["add", "-A"]),
            (true, &["add", "x.log"]),
            (true, &["status", "--short"]),
            (true, &["stash", "-u"]),
            (true, &["ls-files", "-o", "--exclude-standard"]),
            (true, &["check-ignore", "x.log"]),
            (false, &["add", "-A"]),
            (false, &["clean", "-fd"]),
        ] {
            let tmp = TempDir::new().unwrap();
            let root = tmp.path().join("r");
            repository(&root, "--skip-worktree");
            let oid = run(ARKS, &root, &["rev-parse", ":.gitignore"]).stdout;
            let oid = String::from_utf8(oid).unwrap();
            let (dir, name) = oid.trim().split_at(2);
            let object = root.join(".git/objects").join(dir).join(name);
            fs::remove_file(&object).unwrap();
            if damaged {
                fs::write(&object, "junk").unwrap();
            }
            let staged = run(ARKS, &root, &["ls-files", "-s"]).stdout;
            let out = run(program, &root, args);
            let text = format!("{program} {args:?} {damaged}: {out:?}");
            assert_eq!(out.status.code() == Some(0), !damaged, "{text}");
            if damaged {
                assert!(
                    ["x.log", "d/y.o", "u"]
                        .iter()
                        .all(|f| root.join(f).exists()),
                    "{text}"
                );
                assert_eq!(
                    run(ARKS, &root, &["ls-files", "-s"]).stdout,
                    staged,
                    "{text}"
                );
            }
        }
    }
}
