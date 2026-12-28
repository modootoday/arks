//! `read-tree --reset` with one, two and three trees. It goes by the rules of `-m`; entries in
//! conflict are discarded, and with `-u` the edits of the files that change.
//!
//! Cite: <https://git-scm.com/docs/git-read-tree> (`--reset`, `-u`, "Single Tree Merge",
//! "Two Tree Merge", "3-Way Merge").

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const STOCK_GIT_CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", STOCK_GIT_CONFIG)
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

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn put(top: &Path, name: &str, text: &str) {
    fs::write(top.join(name), text).unwrap();
}

fn stage(top: &Path, name: &str, text: &str) {
    put(top, name, text);
    git(top, &["add", name]);
}

/// `main` has `f` and `o`. The other branches begin there: `same` has no change, `changes` has
/// another `f`, `removes` has none, `adds` has also `n`.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    stage(top, "f", "one\n");
    stage(top, "o", "o\n");
    git(top, &["commit", "-qm", "main"]);
    git(top, &["branch", "same"]);
    for branch in ["changes", "removes", "adds"] {
        git(top, &["checkout", "-qb", branch, "main"]);
        match branch {
            "changes" => stage(top, "f", "two\n"),
            "removes" => drop(git(top, &["rm", "-q", "f"])),
            _ => stage(top, "n", "n\n"),
        }
        git(top, &["commit", "-qm", branch]);
    }
    git(top, &["checkout", "-q", "main"]);
    dir
}

fn start_again(top: &Path) {
    for name in [".git/index", "f", "n"] {
        let _ = fs::remove_file(top.join(name));
    }
    git(top, &["reset", "-q", "--hard", "main"]);
}

type Prepare = (&'static str, fn(&Path));

const MARKS: [&str; 2] = ["--assume-unchanged", "--skip-worktree"];

const STATES: [Prepare; 10] = [
    ("no change", |_| {}),
    ("an edit", |top| put(top, "f", "mine\n")),
    ("a staged change", |top| stage(top, "f", "staged\n")),
    ("a new file, edited after add", |top| {
        stage(top, "n", "staged\n");
        put(top, "n", "mine\n");
    }),
    ("a missing file", |top| {
        fs::remove_file(top.join("f")).unwrap();
    }),
    ("an entry that is gone", |top| {
        git(top, &["rm", "-q", "--cached", "f"]);
    }),
    ("an untracked file", |top| put(top, "n", "mine\n")),
    ("a conflict", |top| {
        put(top, "f", "staged\n");
        let id = git(top, &["hash-object", "-w", "f"]);
        let zero = "0".repeat(id.trim().len());
        let entry = |stage| format!("100644 {} {stage}\tf\n", id.trim());
        put(
            top,
            ".git/info/entries",
            &format!("0 {zero}\tf\n{}{}", entry(2), entry(3)),
        );
        let input = fs::File::open(top.join(".git/info/entries")).unwrap();
        let status = Command::new("git")
            .args(["update-index", "--index-info"])
            .current_dir(top)
            .stdin(input)
            .status();
        assert!(status.unwrap().success());
    }),
    ("an edit of a file taken as unchanged", |top| {
        git(top, &["update-index", MARKS[0], "f"]);
        put(top, "f", "mine\n");
    }),
    ("an edit of a file that is not looked at", |top| {
        git(top, &["update-index", MARKS[1], "f"]);
        put(top, "f", "mine\n");
    }),
];

/// Exit code, message, index with its marks, and both files have to be the same with both
/// programs. Gives the exit code and `f`.
fn read_tree(top: &Path, args: &[&str], (state, prepare): Prepare) -> (Option<i32>, String) {
    let mut seen = Vec::new();
    for program in ["git", env!("CARGO_BIN_EXE_arks")] {
        start_again(top);
        prepare(top);
        let mut all = vec!["read-tree"];
        all.extend(args);
        let out = run(program, top, &all);
        let file = |name| fs::read_to_string(top.join(name)).unwrap_or_default();
        seen.push((
            out.status.code(),
            String::from_utf8(out.stderr).unwrap(),
            git(top, &["ls-files", "-s", "-v"]),
            [file("f"), file("n")],
        ));
    }
    let ours = seen.pop().unwrap();
    assert_eq!(ours, seen[0], "read-tree {args:?} with {state}");
    let [f, _] = ours.3;
    (ours.0, f)
}

fn all_states(trees: &[&str]) {
    let dir = repository();
    for new in ["same", "changes", "removes", "adds"] {
        for options in [&["--reset", "-u"][..], &["--reset"]] {
            let args = [options, trees, &[new]].concat();
            for state in STATES {
                read_tree(dir.path(), &args, state);
            }
        }
    }
}

#[test]
fn one_tree() {
    all_states(&[]);
}

#[test]
fn two_trees() {
    all_states(&["main"]);
}

#[test]
fn three_trees() {
    all_states(&["main", "main"]);
}

/// The file of a path that the index does not have is written, or refused with `-m` when there is
/// one already. It is not removed for a tree without the path.
#[test]
fn three_trees_and_a_path_that_the_index_does_not_have() {
    let dir = repository();
    let states: [Prepare; 3] = [
        STATES[5],
        ("an untracked file for the entry", |top| {
            git(top, &["rm", "-q", "--cached", "f"]);
            put(top, "f", "mine\n");
        }),
        ("neither entry nor file", |top| {
            git(top, &["rm", "-q", "f"]);
        }),
    ];
    for trees in [
        ["main", "main", "main"],
        ["main", "changes", "main"],
        ["main", "changes", "changes"],
        ["main", "main", "changes"],
        ["main", "main", "removes"],
        ["removes", "changes", "removes"],
    ] {
        for options in [
            &["--reset", "-u"][..],
            &["-m", "-u"],
            &["-n", "-m", "-u"],
            &["--reset", "-u", "--aggressive"],
        ] {
            for state in states {
                read_tree(dir.path(), &[options, &trees].concat(), state);
            }
        }
    }
}

#[test]
fn an_edit_that_no_tree_asks_to_change_stays() {
    let dir = repository();
    let args = ["--reset", "-u", "main", "adds"];
    for state in [STATES[1], STATES[8], STATES[9]] {
        let (code, f) = read_tree(dir.path(), &args, state);
        assert_eq!((code, f.as_str()), (Some(0), "mine\n"));
    }
}

#[test]
fn a_mark_stays_with_a_file_that_changes() {
    let dir = repository();
    for args in [
        &["-m", "-u", "changes"][..],
        &["-m", "-u", "main", "changes"],
    ] {
        let state: Prepare = ("a file that is not looked at", |top| {
            git(top, &["update-index", MARKS[1], "f"]);
        });
        assert_eq!(read_tree(dir.path(), args, state).0, Some(0));
    }
}

/// A new staged file stays where the new tree has a file in the place of its directory.
#[test]
fn a_staged_file_below_a_file_of_the_new_tree() {
    let dir = repository();
    let top = dir.path();
    git(top, &["checkout", "-qb", "places", "main"]);
    for name in ["d", "e/in", "z"] {
        fs::create_dir_all(top.join(name).parent().unwrap()).unwrap();
        stage(top, name, "new\n");
    }
    git(top, &["commit", "-qm", "places"]);
    for staged in [
        &["d/in"][..],
        &["e"],
        &["z/in"],
        &["z/a", "z/in"],
        &["d/in", "e", "z/in"],
        &["d/in", "z/in"],
    ] {
        for options in [&["-m"][..], &["--reset"], &["--reset", "-u"]] {
            if options.len() == 2 && staged.contains(&"e") {
                continue;
            }
            let mut seen = Vec::new();
            for program in ["git", env!("CARGO_BIN_EXE_arks")] {
                git(top, &["reset", "-q", "--hard", "main"]);
                git(top, &["clean", "-qfdx"]);
                for name in staged {
                    fs::create_dir_all(top.join(name).parent().unwrap()).unwrap();
                    stage(top, name, "staged\n");
                    put(top, name, "mine\n");
                }
                let args = [&["read-tree"], options, &["main", "places"]].concat();
                let out = run(program, top, &args);
                let names = ["d", "d/in", "e", "e/in", "z", "z/a", "z/in"];
                seen.push((
                    out.status.code(),
                    git(top, &["ls-files", "-s"]),
                    names.map(|name| fs::read_to_string(top.join(name)).ok()),
                ));
            }
            assert_eq!(seen[1], seen[0], "{options:?} with {staged:?}");
            if options.len() == 2 {
                let kept = seen[1].2.iter().flatten().filter(|text| *text == "mine\n");
                assert_eq!(kept.count(), staged.len());
            }
        }
    }
}

/// Git leaves both in the index when the first tree has files in that directory and no path of a
/// tree comes after the staged file.
#[test]
fn a_staged_file_in_a_directory_that_becomes_a_file() {
    let dir = repository();
    let top = dir.path();
    for (old, after) in [("z/b", None), ("z/x", None), ("z/b", Some("zz"))] {
        git(top, &["checkout", "-qfB", "directory", "main"]);
        for name in [Some(old), after].into_iter().flatten() {
            fs::create_dir_all(top.join(name).parent().unwrap()).unwrap();
            stage(top, name, "old\n");
        }
        git(top, &["commit", "-qm", "directory"]);
        git(top, &["checkout", "-qB", "file"]);
        git(top, &["rm", "-qr", "z"]);
        stage(top, "z", "new\n");
        git(top, &["commit", "-qm", "file"]);
        for options in [&["-m"][..], &["--reset"], &["--reset", "-u"]] {
            let mut seen = Vec::new();
            for program in ["git", env!("CARGO_BIN_EXE_arks")] {
                git(top, &["checkout", "-qf", "directory"]);
                git(top, &["reset", "-q", "--hard"]);
                git(top, &["clean", "-qfdx"]);
                stage(top, "z/s", "staged\n");
                put(top, "z/s", "mine\n");
                let args = [&["read-tree"], options, &["directory", "file"]].concat();
                let out = run(program, top, &args);
                seen.push((
                    out.status.code(),
                    git(top, &["ls-files", "-s"]),
                    ["z", "z/s"].map(|name| fs::read_to_string(top.join(name)).ok()),
                ));
            }
            assert_eq!(seen[1], seen[0], "{options:?} with {old} and {after:?}");
        }
    }
}
