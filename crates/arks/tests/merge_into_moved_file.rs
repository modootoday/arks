//! A change to a file that the other side has moved goes into the moved file (#1806).
//!
//! Primary: <https://git-scm.com/docs/gitdiffcore> ("diffcore-rename"). The rows are measured
//! with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "Merge Tester");
        command.env(format!("GIT_{who}_EMAIL"), "merge@example.com");
    }
    command
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str]) {
    let out = run(ARKS, root, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

/// Eight lines, of which the first `other` are not the ones of the old file.
fn text(other: usize, word: &str) -> String {
    let line = |n| format!("{}{n}\n", if n <= other { word } else { "a" });
    (1..=8).map(line).collect()
}

/// `d/k` goes; two files come, with so many other lines. The change adds the line `topic`.
struct Moved {
    names: [&'static str; 2],
    other: [usize; 2],
    /// The side with the change has a new file that is as like as these.
    beside: bool,
    /// The side that is merged moves the file, and the current one changes it.
    by_them: bool,
}

impl Moved {
    fn commit(&self, root: &Path, does_move: bool, tail: &str) {
        if does_move {
            ok(root, &["rm", "-q", "d/k"]);
            for ((name, other), word) in self.names.iter().zip(self.other).zip(["x", "c"]) {
                let path = root.join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text(other, word) + tail).unwrap();
                ok(root, &["add", name]);
            }
        } else {
            fs::write(root.join("d/k"), text(0, "") + "topic\n").unwrap();
            if self.beside {
                fs::write(root.join("b"), text(1, "b")).unwrap();
                ok(root, &["add", "b"]);
            }
            ok(root, &["add", "d/k"]);
        }
        ok(root, &["commit", "-q", "-m", "more"]);
    }

    fn history(&self, root: &Path, verb: &str) {
        ok(root, &["init", "-q", "-b", "main"]);
        fs::create_dir(root.join("d")).unwrap();
        fs::write(root.join("d/k"), text(0, "")).unwrap();
        ok(root, &["add", "d/k"]);
        ok(root, &["commit", "-q", "-m", "base"]);
        if verb == "revert" {
            self.commit(root, false, "");
            self.commit(root, true, "topic\n");
            return;
        }
        ok(root, &["checkout", "-q", "-b", "side"]);
        self.commit(root, self.by_them, "");
        ok(root, &["checkout", "-q", "main"]);
        self.commit(root, !self.by_them, "");
    }

    /// Which of the two files `verb` changes.
    fn changed_by(&self, program: &str, verb: &str) -> &'static str {
        let outer = TempDir::new().unwrap();
        let root = &outer.path().join("work");
        fs::create_dir(root).unwrap();
        self.history(root, verb);
        let out = match verb {
            "merge" => run(program, root, &["merge", "-q", "--no-edit", "side"]),
            "revert" => run(program, root, &["revert", "--no-edit", "HEAD~1"]),
            "rebase" => {
                ok(root, &["checkout", "-q", "side"]);
                run(program, root, &["rebase", "-q", "main"])
            }
            "am" => {
                ok(root, &["format-patch", "-q", "-1", "-o", "../mail", "side"]);
                let mut mails = fs::read_dir(outer.path().join("mail")).unwrap();
                let mail = mails.next().unwrap().unwrap().path();
                run(program, root, &["am", "-q", "-3", mail.to_str().unwrap()])
            }
            _ => run(program, root, &[verb, "side"]),
        };
        assert!(out.status.success(), "{program} {verb}: {out:?}");
        assert!(!root.join("d/k").exists(), "{program} {verb}");
        let has = |name: &str| {
            let text = fs::read_to_string(root.join(name)).unwrap();
            text.contains("topic") != (verb == "revert")
        };
        let [first, second] = self.names;
        match (has(first), has(second)) {
            (true, false) => first,
            (false, true) => second,
            both => panic!("{program} {verb}: {both:?}"),
        }
    }
}

fn check(moved: &Moved, expected: &str) {
    let git = Command::new("git").arg("--version").output().is_ok();
    for program in ["git", ARKS].into_iter().filter(|p| git || *p == ARKS) {
        for verb in ["merge", "cherry-pick", "revert", "rebase", "am"] {
            let got = moved.changed_by(program, verb);
            assert_eq!(got, expected, "{program} {verb}");
        }
    }
}

const EQUAL: Moved = Moved {
    names: ["k", "c"],
    other: [1, 1],
    beside: false,
    by_them: false,
};

#[test]
fn the_file_that_kept_its_name_goes_before_an_equal_one() {
    check(&EQUAL, "k");
}

#[test]
fn the_file_that_kept_its_name_goes_before_a_nearer_one() {
    check(
        &Moved {
            other: [2, 1],
            ..EQUAL
        },
        "k",
    );
}

#[test]
fn a_nearer_file_goes_before_a_far_one_with_the_name() {
    check(
        &Moved {
            other: [3, 1],
            ..EQUAL
        },
        "c",
    );
}

#[test]
fn a_file_with_the_same_content_goes_first() {
    check(
        &Moved {
            other: [1, 0],
            ..EQUAL
        },
        "c",
    );
}

#[test]
fn a_new_file_of_the_other_side_changes_nothing() {
    let beside = Moved {
        beside: true,
        ..EQUAL
    };
    check(&beside, "k");
}

#[test]
fn the_merged_side_can_be_the_one_that_moves() {
    let by_them = Moved {
        by_them: true,
        ..EQUAL
    };
    check(&by_them, "k");
}

#[test]
fn of_two_files_with_the_name_the_nearer_one_is_taken() {
    let names = ["e/k", "f/k"];
    for (other, expected) in [([2, 1], "f/k"), ([1, 2], "e/k")] {
        check(
            &Moved {
                names,
                other,
                ..EQUAL
            },
            expected,
        );
    }
}

/// We rename `a` to `e` and they rename it to `n`; `own` are the files that the other side has
/// under the new name, as files of their own. None of the two contents is left out.
#[test]
fn two_new_names_keep_the_other_files_of_these_names() {
    let git = Command::new("git").arg("--version").output().is_ok();
    for own in [&[][..], &["n"], &["e"], &["e", "n"]] {
        for verb in ["merge", "cherry-pick", "rebase"] {
            let results = ["git", ARKS].into_iter().filter(|p| git || *p == ARKS);
            for program in results {
                let outer = TempDir::new().unwrap();
                let root = outer.path();
                let new_file = |name: &str| {
                    if own.contains(&name) {
                        fs::write(root.join(name), format!("own {name}\n")).unwrap();
                        ok(root, &["add", name]);
                    }
                };
                ok(root, &["init", "-q", "-b", "main"]);
                fs::write(root.join("a"), text(0, "")).unwrap();
                ok(root, &["add", "a"]);
                ok(root, &["commit", "-q", "-m", "base"]);
                ok(root, &["checkout", "-q", "-b", "side"]);
                ok(root, &["mv", "a", "n"]);
                new_file("e");
                ok(root, &["commit", "-q", "-m", "side"]);
                ok(root, &["checkout", "-q", "main"]);
                ok(root, &["mv", "a", "e"]);
                new_file("n");
                ok(root, &["commit", "-q", "-m", "main"]);
                let out = run(program, root, &[verb, "side"]);
                let name = format!("{program} {verb}, {own:?}: {out:?}");
                assert_eq!(out.status.code(), Some(1), "{name}");
                // A rebase has the sides the other way round.
                let ours = if verb == "rebase" { "3" } else { "2" };
                let theirs = if verb == "rebase" { "2" } else { "3" };
                let mut expected = vec![["a", "1"], ["e", ours], ["n", theirs]];
                if own.contains(&"n") {
                    expected.push(["n", ours]);
                }
                if own.contains(&"e") {
                    expected.push(["e", theirs]);
                }
                expected.sort_unstable();
                let list = run(ARKS, root, &["ls-files", "-s"]).stdout;
                let list = String::from_utf8(list).unwrap();
                let stages: Vec<[&str; 2]> = list
                    .lines()
                    .map(|line| {
                        let (entry, path) = line.split_once('\t').unwrap();
                        [path, entry.rsplit(' ').next().unwrap()]
                    })
                    .collect();
                assert_eq!(stages, expected, "{name}");
                for file in own {
                    let text = fs::read_to_string(root.join(file)).unwrap();
                    assert!(text.contains(&format!("own {file}\n")), "{name}: {text}");
                    assert!(text.contains("a5\n"), "{name}: {text}");
                }
                assert!(!root.join("a").exists(), "{name}");
            }
        }
    }
}
