//! A merge that gives a file the version that our side has does not touch it, so an edit in it is
//! no obstacle. Compared with git.
//! Cite: <https://git-scm.com/docs/git-merge> (PRE-MERGE CHECKS).

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

type Edit = fn(&Path);

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, out) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}");
    out
}

/// Nine lines, some of them with another text.
fn text(changes: &[(usize, &str)]) -> String {
    (1..=9)
        .map(|n| match changes.iter().find(|(line, _)| *line == n) {
            Some((_, text)) => format!("{text}\n"),
            None => format!("{n}\n"),
        })
        .collect()
}

/// Both sides change the last line of `f` in the same way, ours the first one too. `side` has a
/// new file `s` as well, and `more` changes of `f`.
fn repository(more: &[(usize, &str)]) -> TempDir {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    let commit = |changes: &[(usize, &str)]| {
        fs::write(dir.join("f"), text(changes)).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", "c"]);
    };
    commit(&[]);
    git(dir, &["checkout", "-q", "-b", "side"]);
    fs::write(dir.join("s"), "s\n").unwrap();
    commit(&[&[(9, "both")], more].concat());
    git(dir, &["checkout", "-q", "main"]);
    commit(&[(1, "ours"), (9, "both")]);
    outer
}

const EDITS: [(&str, Edit); 4] = [
    ("nothing", |_| {}),
    ("an edit", |f| {
        fs::write(f, text(&[(1, "ours"), (5, "edit"), (9, "both")])).unwrap();
    }),
    ("deleted", |f| fs::remove_file(f).unwrap()),
    ("a directory", |f| {
        fs::remove_file(f).unwrap();
        fs::create_dir(f).unwrap();
        fs::write(f.join("z"), "z\n").unwrap();
    }),
];

type After = (Option<i32>, [String; 2], [Option<String>; 2]);

/// The exit code, the state and the files after `prepare` and the command.
fn after(program: &str, args: &[&str], more: &[(usize, &str)], prepare: impl Fn(&Path)) -> After {
    let outer = repository(more);
    let dir = outer.path();
    prepare(dir);
    let code = run(program, dir, args).0;
    let state = [&["status", "--porcelain"][..], &["ls-files", "-s"]];
    let file = dir.join("f");
    let files = [&file, &file.join("z")].map(|f| fs::read_to_string(f).ok());
    (code, state.map(|args| git(dir, args)), files)
}

#[test]
fn a_file_that_stays_as_it_is_can_have_an_edit() {
    for args in [
        &["merge", "-q", "--no-edit", "side"][..],
        &["merge", "-q", "--no-commit", "side"],
        &["merge", "-q", "--squash", "side"],
        &["cherry-pick", "side"],
    ] {
        for (what, edit) in EDITS {
            let [theirs, ours] =
                ["git", ARKS].map(|program| after(program, args, &[], |dir| edit(&dir.join("f"))));
            assert_eq!(ours, theirs, "{args:?} {what}");
            assert_eq!(ours.0, Some(0), "{args:?} {what}");
        }
    }
}

#[test]
fn an_edit_stops_a_merge_that_writes_the_file() {
    let edited = text(&[(1, "ours"), (5, "edit"), (9, "both")]);
    let other = &[(7, "theirs")][..];
    for (args, more) in [
        (&["merge", "-q", "--no-edit", "side"][..], other),
        (&["merge", "-q", "-s", "resolve", "side"], other),
        // `resolve` writes the file also when it gets our version.
        (&["merge", "-q", "-s", "resolve", "side"], &[]),
        (&["cherry-pick", "side"], other),
        (&["cherry-pick", "-n", "side"], other),
    ] {
        // `cherry-pick -n` of git merges with what is staged.
        let states = if args[1] == "-n" {
            &[false][..]
        } else {
            &[false, true]
        };
        for &staged in states {
            let [theirs, ours] = ["git", ARKS].map(|program| {
                after(program, args, more, |dir| {
                    fs::write(dir.join("f"), &edited).unwrap();
                    if staged {
                        git(dir, &["add", "f"]);
                    }
                })
            });
            assert_ne!(ours.0, Some(0), "{args:?} {staged}");
            assert_eq!(ours, theirs, "{args:?} {staged}");
            assert_eq!(ours.2[0].as_ref(), Some(&edited), "{args:?} {staged}");
        }
    }
}
