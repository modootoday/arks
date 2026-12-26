//! One side renames a file, and the other deletes it or makes a symbolic link of it.
//!
//! The expected results are those of git 2.43.0 and 2.56.1, which run here too when git is
//! installed.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    command.args(args).current_dir(root);
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "T");
        command.env(format!("GIT_{who}_EMAIL"), "t@example.com");
        command.env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_CONFIG_GLOBAL", root.join("no-config"));
    command.env("GIT_EDITOR", "true");
    command.env("ARKS_PERSONALITY", "git");
    command.output().unwrap()
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output().is_ok();
    let all = ["git", ARKS].into_iter();
    all.filter(|p| git || *p == ARKS).collect()
}

/// Twelve lines, the fifth of them changed or not.
fn text(is_changed: bool) -> String {
    let fifth = if is_changed { "changed" } else { "line 5" };
    let line = |n| match n {
        5 => format!("{fifth}\n"),
        _ => format!("line {n}\n"),
    };
    (1..=12).map(line).collect()
}

/// What a commit does.
#[derive(Clone, Copy)]
enum Step {
    /// Move the first file to the second name, with a change or without.
    Move(&'static str, &'static str, bool),
    /// Make a link to the second name.
    Link(&'static str, &'static str),
    Delete(&'static str),
    Add(&'static str),
    /// Copy the first file to the second name.
    Copy(&'static str, &'static str),
    /// Write the second text into the fifth line.
    Change(&'static str, &'static str),
    Executable(&'static str),
}

fn commit(root: &Path, steps: &[Step]) {
    for step in steps {
        match *step {
            Step::Move(old, new, is_changed) => {
                ok(root, &["mv", old, new]);
                fs::write(root.join(new), text(is_changed)).unwrap();
                ok(root, &["add", new]);
            }
            Step::Link(name, target) => {
                let _ = fs::remove_file(root.join(name));
                symlink(target, root.join(name)).unwrap();
                ok(root, &["add", name]);
            }
            Step::Copy(old, new) => {
                fs::copy(root.join(old), root.join(new)).unwrap();
                ok(root, &["add", new]);
            }
            Step::Change(name, fifth) => {
                fs::write(root.join(name), text(false).replace("line 5", fifth)).unwrap();
                ok(root, &["add", name]);
            }
            Step::Executable(name) => {
                fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o755)).unwrap();
                ok(root, &["add", name]);
            }
            Step::Delete(name) => drop(ok(root, &["rm", "-q", name])),
            Step::Add(name) => {
                fs::write(root.join(name), "new\n").unwrap();
                ok(root, &["add", name]);
            }
        }
    }
    ok(root, &["commit", "-q", "-m", "step"]);
}

/// The branches `main` and `side`, which are checked out in this order at the end.
fn branches(root: &Path, main: &[Step], side: &[Step]) {
    ok(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a"), text(false)).unwrap();
    ok(root, &["add", "a"]);
    ok(root, &["commit", "-q", "-m", "base"]);
    ok(root, &["checkout", "-q", "-b", "side"]);
    commit(root, side);
    ok(root, &["checkout", "-q", "main"]);
    commit(root, main);
}

fn stages(root: &Path) -> Vec<String> {
    let list = ok(root, &["ls-files", "-s"]);
    let line = |line: &str| {
        let (entry, path) = line.split_once('\t').unwrap();
        let (mode, stage) = (&entry[..3], &entry[entry.len() - 1..]);
        format!("{path} {stage} {mode}")
    };
    list.lines().map(line).collect()
}

#[test]
fn a_file_that_one_side_moves_and_the_other_makes_a_link() {
    for is_changed in [false, true] {
        let moved = [Step::Move("a", "k", is_changed)];
        let link = [Step::Link("a", "z")];
        for (is_ours, main, side) in [(true, &moved, &link), (false, &link, &moved)] {
            for verb in ["merge", "cherry-pick", "rebase"] {
                for program in programs() {
                    let dir = TempDir::new().unwrap();
                    let root = dir.path();
                    branches(root, main, side);
                    let out = run(program, root, &[verb, "side"]);
                    let name = format!("{program} {verb}, {is_changed}, {is_ours}: {out:?}");
                    assert_eq!(out.status.code(), Some(1), "{name}");
                    // A rebase has the sides the other way round.
                    let stage = if is_ours == (verb == "rebase") { 3 } else { 2 };
                    let expected = ["a 0 120".into(), "k 1 100".into(), format!("k {stage} 100")];
                    assert_eq!(stages(root), expected, "{name}");
                    let link = fs::read_link(root.join("a")).expect(&name);
                    assert_eq!(link, Path::new("z"), "{name}");
                    let is_link = root.join("k").symlink_metadata().unwrap().is_symlink();
                    assert!(!is_link, "{name}");
                    let kept = fs::read_to_string(root.join("k")).unwrap();
                    assert_eq!(kept, text(is_changed), "{name}");
                }
            }
        }
    }
}

/// `main` and `side` merged each other after their first commit and kept their own files.
struct Crossed {
    name: &'static str,
    first: [&'static [Step]; 2],
    next: [&'static [Step]; 2],
    exit: i32,
    stages: &'static [&'static str],
}

const CROSSED: [Crossed; 3] = [
    Crossed {
        name: "moved on, against a deletion",
        first: [
            &[Step::Move("a", "n", false)],
            &[Step::Move("a", "e", false)],
        ],
        next: [&[Step::Move("n", "m", false)], &[Step::Delete("e")]],
        exit: 1,
        stages: &["m 1 100", "m 2 100"],
    },
    Crossed {
        name: "moved on and changed, against a deletion",
        first: [
            &[Step::Move("a", "n", false)],
            &[Step::Move("a", "e", false)],
        ],
        next: [&[Step::Move("n", "m", true)], &[Step::Delete("e")]],
        exit: 1,
        stages: &["m 1 100", "m 2 100"],
    },
    Crossed {
        name: "a move against a link, before the merges",
        first: [&[Step::Move("a", "n", true)], &[Step::Link("a", "z")]],
        next: [
            &[Step::Delete("n"), Step::Link("a", "y")],
            &[Step::Add("k")],
        ],
        exit: 0,
        stages: &["a 0 120", "k 0 100"],
    },
];

#[test]
fn a_moved_file_after_the_branches_merged_each_other() {
    for state in &CROSSED {
        for args in [
            &["merge", "--no-edit", "side"][..],
            &["pull", "-q", "--no-rebase", "--no-edit", ".", "side"],
        ] {
            for program in programs() {
                let dir = TempDir::new().unwrap();
                let root = dir.path();
                branches(root, state.first[0], state.first[1]);
                ok(root, &["tag", "one", "main"]);
                ok(root, &["tag", "two", "side"]);
                for (branch, other, steps) in [
                    ("side", "one", state.next[1]),
                    ("main", "two", state.next[0]),
                ] {
                    ok(root, &["checkout", "-q", branch]);
                    ok(root, &["merge", "-q", "-s", "ours", "-m", "all", other]);
                    commit(root, steps);
                }
                let out = run(program, root, args);
                let name = format!("{program} {args:?}, {}: {out:?}", state.name);
                assert_eq!(out.status.code(), Some(state.exit), "{name}");
                assert_eq!(stages(root), state.stages, "{name}");
            }
        }
    }
}

/// Both sides rename the file, and ours has the same content at their new name as well.
#[test]
fn the_same_content_at_the_new_name_of_the_other_side() {
    for verb in ["merge", "cherry-pick", "rebase"] {
        for program in programs() {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            let ours = [Step::Move("a", "e", false), Step::Copy("e", "n")];
            branches(root, &ours, &[Step::Move("a", "n", false)]);
            let out = run(program, root, &[verb, "side"]);
            let name = format!("{program} {verb}: {out:?}");
            assert_eq!(out.status.code(), Some(1), "{name}");
            let stage = if verb == "rebase" { 3 } else { 2 };
            let mut expected = vec!["a 1 100".to_string(), format!("e {stage} 100")];
            expected.extend(["n 2 100".to_string(), "n 3 100".to_string()]);
            assert_eq!(stages(root), expected, "{name}");
            for file in ["e", "n"] {
                let kept = fs::read_to_string(root.join(file)).unwrap();
                assert_eq!(kept, text(false), "{name}");
            }
        }
    }
}

/// Our side and theirs, and the command that merges them. For `revert`, the commit that it
/// undoes had taken back what their side did.
fn sides(root: &Path, verb: &str, main: &[Step], side: &[Step]) -> Vec<&'static str> {
    if verb == "revert" {
        ok(root, &["init", "-q", "-b", "main"]);
        fs::write(root.join("a"), text(false)).unwrap();
        ok(root, &["add", "a"]);
        ok(root, &["commit", "-q", "-m", "base"]);
        commit(root, side);
        ok(root, &["rm", "-q", "-r", "-f", "."]);
        ok(root, &["checkout", "-q", "HEAD^", "--", "a"]);
        ok(root, &["commit", "-q", "-m", "undo"]);
        commit(root, main);
        return vec!["revert", "--no-edit", "HEAD^"];
    }
    branches(root, main, side);
    match verb {
        "merge" => vec!["merge", "--no-edit", "side"],
        "pull" => vec!["pull", "-q", "--no-rebase", "--no-edit", ".", "side"],
        "rebase" => vec!["rebase", "side"],
        _ => vec!["cherry-pick", "side"],
    }
}

const COMMANDS: [&str; 5] = ["merge", "pull", "cherry-pick", "revert", "rebase"];

/// One side renames `a` to `n`; the other changes `a` and has the same `n` as the first.
/// What is at `n` on our side is taken: the change is there when we renamed the file, and in
/// no file when the other side did. The change can be on the line that the renaming side
/// changed too; then `n` has conflict markers, and the command still ends with 0.
#[test]
fn a_changed_file_and_the_same_file_at_the_new_name() {
    for (is_ours, is_same_line) in [(false, false), (true, false), (false, true), (true, true)] {
        for verb in COMMANDS {
            for program in programs() {
                let dir = TempDir::new().unwrap();
                let root = dir.path();
                let moved = [Step::Move("a", "n", is_same_line)];
                let there = if is_same_line { "changed" } else { "line 5" };
                let kept = [
                    Step::Copy("a", "n"),
                    Step::Change("n", there),
                    Step::Change("a", "other"),
                ];
                let (main, side) = if is_ours {
                    (&moved[..], &kept[..])
                } else {
                    (&kept[..], &moved[..])
                };
                let args = sides(root, verb, main, side);
                let out = run(program, root, &args);
                let name = format!("{program} {args:?}, {is_ours}, {is_same_line}: {out:?}");
                assert_eq!(out.status.code(), Some(0), "{name}");
                assert_eq!(stages(root), ["n 0 100"], "{name}");
                assert!(!root.join("a").exists(), "{name}");
                let result = fs::read_to_string(root.join("n")).unwrap();
                // A rebase has the sides the other way round.
                let is_taken = is_ours != (verb == "rebase");
                let marks = result.lines().filter(|l| l.starts_with("<<<<<<<")).count();
                assert_eq!(
                    marks,
                    usize::from(is_taken && is_same_line),
                    "{name}: {result}"
                );
                assert_eq!(result.contains("other\n"), is_taken, "{name}: {result}");
                // The conflict is named, but not by `rebase`.
                let said = String::from_utf8_lossy(&out.stdout);
                let is_named =
                    said.contains("CONFLICT (rename involved in collision): rename of a");
                assert_eq!(is_named, is_same_line && verb != "rebase", "{name}");
                assert_eq!(
                    result.contains("changed\n"),
                    is_same_line,
                    "{name}: {result}"
                );
            }
        }
    }
}

/// The same with another file at `n`: a conflict, with both files in the index.
#[test]
fn a_changed_file_and_another_file_at_the_new_name() {
    for is_ours in [false, true] {
        for is_mode in [false, true] {
            for verb in COMMANDS {
                for program in programs() {
                    let dir = TempDir::new().unwrap();
                    let root = dir.path();
                    let moved = [Step::Move("a", "n", false)];
                    let last = if is_mode {
                        Step::Executable("n")
                    } else {
                        Step::Change("n", "line 5x")
                    };
                    let kept = [Step::Copy("a", "n"), last, Step::Change("a", "other")];
                    let (main, side) = if is_ours {
                        (&moved[..], &kept[..])
                    } else {
                        (&kept[..], &moved[..])
                    };
                    let args = sides(root, verb, main, side);
                    let out = run(program, root, &args);
                    let name = format!("{program} {args:?}, {is_ours}, {is_mode}: {out:?}");
                    assert_eq!(out.status.code(), Some(1), "{name}");
                    let is_kept_first = is_ours == (verb == "rebase");
                    let mode = |is_kept| {
                        if is_kept && is_mode {
                            "100755"
                        } else {
                            "100644"
                        }
                    };
                    let list = ok(root, &["ls-files", "-s"]);
                    let found: Vec<(&str, &str)> =
                        list.lines().map(|l| (&l[..6], &l[l.len() - 3..])).collect();
                    let expected = [
                        (mode(is_kept_first), "2\tn"),
                        (mode(!is_kept_first), "3\tn"),
                    ];
                    assert_eq!(found, expected, "{name}");
                    let result = fs::read_to_string(root.join("n")).unwrap();
                    assert!(
                        result.contains("<<<<<<<") && result.contains("other\n"),
                        "{name}: {result}"
                    );
                }
            }
        }
    }
}

/// The same with a link at `n`: a conflict, with the link and the file in the index. git gives the
/// file a name of its own, `n~side`, which `arks` does not do yet.
#[test]
fn a_changed_file_and_a_link_at_the_new_name() {
    for is_ours in [false, true] {
        for program in programs() {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            let moved = [Step::Move("a", "n", false)];
            let kept = [Step::Link("n", "z"), Step::Change("a", "other")];
            let (main, side) = if is_ours {
                (&moved[..], &kept[..])
            } else {
                (&kept[..], &moved[..])
            };
            branches(root, main, side);
            let out = run(program, root, &["merge", "side"]);
            let name = format!("{program}, {is_ours}: {out:?}");
            assert_eq!(out.status.code(), Some(1), "{name}");
            let (link, file) = if is_ours { (3, 2) } else { (2, 3) };
            let staged = stages(root);
            for expected in [format!(" {link} 120"), format!(" {file} 100")] {
                let found = staged.iter().filter(|s| s.ends_with(&expected)).count();
                assert_eq!(found, 1, "{name}: {staged:?}");
            }
            assert_eq!(staged.len(), 2, "{name}: {staged:?}");
            // Nothing is lost: the text that was changed, and where the link points to.
            let content = |stage: i32| {
                let entry = staged.iter().find(|s| s.contains(&format!(" {stage} ")));
                let path = entry.unwrap().split(' ').next().unwrap();
                ok(root, &["cat-file", "blob", &format!(":{stage}:{path}")])
            };
            assert_eq!(
                content(file),
                text(false).replace("line 5", "other"),
                "{name}"
            );
            assert_eq!(content(link), "z", "{name}");
            if !is_ours {
                let target = fs::read_link(root.join("n")).unwrap();
                assert_eq!(target, Path::new("z"), "{name}");
            }
        }
    }
}
