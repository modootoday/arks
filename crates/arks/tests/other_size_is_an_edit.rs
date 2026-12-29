//! A file with another size than its entry records is an edited one, also when only its line ends
//! differ. Every row runs with stock Git too, on a repository of its own.
//! Cite: <https://git-scm.com/docs/gitformat-index>, <https://git-scm.com/docs/git-config>
//! (`core.autocrlf`).

use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// What was done to the file `a`, which is `a\nb\n` in its entry, before `core.autocrlf` is set.
#[derive(Clone, Copy, Debug)]
enum Before {
    /// It got other line ends.
    LineEnds,
    /// It got another time.
    Time,
    /// Its entry was made without a look at a file, and it got other line ends.
    NoRecord,
}

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.with_extension("global"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn make_old(file: &Path) {
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let file = File::options().write(true).open(file).unwrap();
    file.set_modified(time).unwrap();
}

/// `main` with a stash, `other`, which changes `a`, `undo`, which takes that back,
/// and `gone` without `a`.
fn setup(dir: &Path, before: Before) {
    let a = dir.join("a");
    fs::create_dir(dir).unwrap();
    fs::write(
        dir.with_extension("global"),
        "[maintenance]\n\tauto = false\n",
    )
    .unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    fs::write(&a, "a\nb\n").unwrap();
    git(dir, &["add", "a"]);
    git(dir, &["commit", "-q", "-m", "base"]);
    git(dir, &["checkout", "-q", "-b", "other"]);
    fs::write(&a, "other\n").unwrap();
    git(dir, &["commit", "-q", "-a", "-m", "other"]);
    git(dir, &["checkout", "-q", "-b", "undo"]);
    fs::write(&a, "a\nb\n").unwrap();
    git(dir, &["commit", "-q", "-a", "-m", "undo"]);
    git(dir, &["checkout", "-q", "-b", "gone"]);
    git(dir, &["rm", "-q", "a"]);
    git(dir, &["commit", "-q", "-m", "gone"]);
    git(dir, &["checkout", "-q", "main"]);
    fs::write(&a, "stash\n").unwrap();
    git(dir, &["stash", "-q"]);
    make_old(&a);
    git(dir, &["update-index", "-q", "--refresh"]);
    git(dir, &["config", "core.autocrlf", "true"]);
    match before {
        Before::LineEnds => fs::write(&a, "a\r\nb\r\n").unwrap(),
        Before::Time => fs::write(&a, "a\nb\n").unwrap(),
        Before::NoRecord => {
            let entry = format!("100644,{},a", git(dir, &["rev-parse", ":a"]));
            git(dir, &["update-index", "--cacheinfo", &entry]);
            fs::write(&a, "a\r\nb\r\n").unwrap();
        }
    }
}

/// Whether `args` succeeds and what it prints then, and the file `a` and the commit after it. What
/// a refused command prints is no part of this: git adds "Already up to date." to the refusal of a
/// merge when only the line ends were changed.
/// The code of `stash apply` for an edited file differs between git 2.43.0 and 2.56.1.
fn outcome(program: &str, before: Before, args: &[&str]) -> (bool, String, String, String) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("r");
    setup(&dir, before);
    let out = run(program, &dir, args);
    let is_done = out.status.success();
    let text = String::from_utf8(out.stdout).unwrap();
    let a = fs::read_to_string(dir.join("a")).unwrap_or_default();
    (
        is_done,
        if is_done { text } else { String::new() },
        a,
        git(&dir, &["rev-parse", "HEAD"]),
    )
}

/// Runs `args` with both programs. Whether `a` is the file that it was.
fn stays(before: Before, args: &[&str]) -> bool {
    let arks = outcome(ARKS, before, args);
    let stock = outcome("git", before, args);
    assert_eq!(arks, stock, "{before:?}: {args:?}");
    let was = match before {
        Before::Time => "a\nb\n",
        Before::LineEnds | Before::NoRecord => "a\r\nb\r\n",
    };
    arks.2 == was
}

/// Commands that write another `a`.
const WRITERS: [&[&str]; 8] = [
    &["checkout", "-q", "other"],
    &["switch", "-q", "other"],
    &["merge", "-q", "other"],
    &["merge", "-q", "--no-ff", "-m", "m", "other"],
    &["cherry-pick", "other"],
    &["revert", "--no-edit", "undo"],
    &["pull", "-q", "--ff-only", ".", "other"],
    &["stash", "apply", "-q"],
];

fn has_stock_git() -> bool {
    let is_there = Command::new("git").arg("--version").output().is_ok();
    if !is_there {
        eprintln!("skip: stock git not installed");
    }
    is_there
}

#[test]
fn other_line_ends_are_kept() {
    if !has_stock_git() {
        return;
    }
    for args in WRITERS {
        assert!(stays(Before::LineEnds, args), "{args:?}");
    }
    let more: [&[&str]; 3] = [
        &["rm", "a"],
        &["rebase", "-q", "other"],
        &["reset", "-q", "--keep", "other"],
    ];
    for args in more {
        assert!(stays(Before::LineEnds, args), "{args:?}");
    }
}

#[test]
fn other_line_ends_are_shown() {
    if !has_stock_git() {
        return;
    }
    let shows: [&[&str]; 4] = [
        &["status", "--porcelain"],
        &["ls-files", "-m"],
        &["describe", "--always", "--dirty"],
        &["diff-files", "--name-only"],
    ];
    for args in shows {
        assert!(stays(Before::LineEnds, args), "{args:?}");
    }
}

#[test]
fn other_line_ends_go_to_the_stash() {
    if !has_stock_git() {
        return;
    }
    // The stash has the content of the commit, so the commands go on.
    assert!(!stays(
        Before::LineEnds,
        &["rebase", "-q", "--autostash", "other"]
    ));
    assert!(!stays(
        Before::LineEnds,
        &["merge", "-q", "--autostash", "other"]
    ));
    assert!(stays(Before::LineEnds, &["stash", "push", "-q"]));
    for program in [ARKS, "git"] {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("r");
        setup(&dir, Before::LineEnds);
        run(program, &dir, &["stash", "push", "-q"]);
        let list = git(&dir, &["stash", "list"]);
        assert_eq!(list.lines().count(), 2, "{program}: {list}");
        assert_eq!(git(&dir, &["status", "--porcelain"]), "", "{program}");
    }
}

#[test]
fn other_line_ends_are_nothing_to_merge() {
    if !has_stock_git() {
        return;
    }
    let goes_on: [&[&str]; 6] = [
        &["checkout", "-m", "gone"],
        &["checkout", "-m", "other"],
        &["checkout", "-m", "-b", "new", "other"],
        &["checkout", "-m", "--detach", "other"],
        &["checkout", "--conflict=diff3", "other"],
        &["switch", "-m", "other"],
    ];
    for args in goes_on {
        for before in [Before::LineEnds, Before::NoRecord] {
            // The lines that git prints differ between 2.43.0 and 2.56.1.
            let (arks, stock) = (outcome(ARKS, before, args), outcome("git", before, args));
            assert_eq!((arks.0, &arks.2, arks.3), (stock.0, &stock.2, stock.3));
            let file = if args.contains(&"gone") {
                ""
            } else {
                "other\r\n"
            };
            assert_eq!((stock.0, &*stock.2), (true, file), "{args:?}");
        }
    }
}

#[test]
fn another_time_is_no_edit() {
    if !has_stock_git() {
        return;
    }
    for args in WRITERS {
        assert!(!stays(Before::Time, args), "{args:?}");
    }
    assert!(stays(Before::Time, &["status", "--porcelain"]));
}

#[test]
fn an_entry_without_a_record_has_no_size() {
    if !has_stock_git() {
        return;
    }
    let goes_on: [&[&str]; 3] = [
        &["checkout", "-q", "other"],
        &["switch", "-q", "other"],
        &["merge", "-q", "other"],
    ];
    for args in goes_on {
        assert!(!stays(Before::NoRecord, args), "{args:?}");
    }
    assert!(stays(Before::NoRecord, &["status", "--porcelain"]));
}
