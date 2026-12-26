//! Two old files are like one new file, and the other side changed one of them or both.
//!
//! The expected results are those of git 2.43.0 and 2.56.1, which run here too when git is
//! installed.

use std::fs;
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

/// Thirty lines and the ones that are given.
fn text(last: &[&str]) -> String {
    let lines = (1..=30).map(|n| format!("line {n}\n"));
    lines.chain(last.iter().map(|l| format!("{l}\n"))).collect()
}

const OF_A: [&str; 6] = ["a1", "a2", "a3", "a4", "a5", "a6"];

/// The new file, its text, the changed files, and where the merge puts the change: into the
/// new file, or it stops with a conflict about a file.
struct Row {
    new: &'static str,
    is_same: bool,
    changed: &'static [&'static str],
    into_new: Option<&'static str>,
    conflict: Option<&'static str>,
}

const fn row(
    new: &'static str,
    changed: &'static [&'static str],
    into_new: Option<&'static str>,
    conflict: Option<&'static str>,
) -> Row {
    Row {
        new,
        is_same: false,
        changed,
        into_new,
        conflict,
    }
}

const fn same(row: Row) -> Row {
    Row {
        is_same: true,
        ..row
    }
}

const ROWS: [Row; 12] = [
    row("n", &["a"], Some("a"), None),
    row("n", &["b"], Some("b"), None),
    row("n", &["a", "b"], Some("b"), Some("a")),
    row("d/a", &["a"], Some("a"), None),
    row("d/a", &["b"], Some("b"), None),
    row("d/a", &["a", "b"], Some("a"), Some("b")),
    row("d/b", &["a"], Some("a"), None),
    row("d/b", &["b"], Some("b"), None),
    row("d/b", &["a", "b"], Some("b"), Some("a")),
    // The new file has the content of `b`.
    same(row("n", &["a"], None, Some("a"))),
    same(row("n", &["b"], Some("b"), None)),
    same(row("n", &["a", "b"], Some("b"), Some("a"))),
];

fn repository(root: &Path, row: &Row, is_ours: bool) {
    ok(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a"), text(&OF_A)).unwrap();
    fs::write(root.join("b"), text(&["b1"])).unwrap();
    ok(root, &["add", "a", "b"]);
    ok(root, &["commit", "-q", "-m", "base"]);
    ok(root, &["branch", "side"]);
    for branch in ["side", "main"] {
        ok(root, &["checkout", "-q", branch]);
        if is_ours == (branch == "main") {
            for name in row.changed {
                let old = fs::read_to_string(root.join(name)).unwrap();
                let new = old.replace("line 9\n", &format!("{name} changed\n"));
                fs::write(root.join(name), new).unwrap();
                ok(root, &["add", name]);
            }
        } else {
            ok(root, &["rm", "-q", "a", "b"]);
            fs::create_dir_all(root.join("d")).unwrap();
            let last = if row.is_same { "b1" } else { "n" };
            fs::write(root.join(row.new), text(&[last])).unwrap();
            ok(root, &["add", row.new]);
        }
        ok(root, &["commit", "-q", "-m", branch]);
    }
}

#[test]
fn a_change_goes_from_the_file_that_was_changed() {
    for row in &ROWS {
        for is_ours in [true, false] {
            for program in programs() {
                let dir = TempDir::new().unwrap();
                let root = dir.path();
                repository(root, row, is_ours);
                let out = run(program, root, &["merge", "--no-edit", "side"]);
                let name = format!(
                    "{program} {} {}, changed {:?}, {is_ours}: {out:?}",
                    row.new, row.is_same, row.changed
                );
                let exit = i32::from(row.conflict.is_some());
                assert_eq!(out.status.code(), Some(exit), "{name}");
                let list = ok(root, &["ls-files", "-s"]);
                let found: Vec<&str> = list.lines().map(|line| &line[48..]).collect();
                let mut expected = Vec::new();
                if let Some(path) = row.conflict {
                    let stage = if is_ours { 2 } else { 3 };
                    expected.push(format!("1\t{path}"));
                    expected.push(format!("{stage}\t{path}"));
                }
                expected.push(format!("0\t{}", row.new));
                expected.sort_by_key(|line| line[2..].to_string());
                assert_eq!(found, expected, "{name}");
                let result = fs::read_to_string(root.join(row.new)).unwrap();
                let changes: Vec<&str> =
                    result.lines().filter(|l| l.ends_with("changed")).collect();
                let expected: Vec<String> = row
                    .into_new
                    .iter()
                    .map(|from| format!("{from} changed"))
                    .collect();
                assert_eq!(changes, expected, "{name}");
                if let Some(path) = row.conflict {
                    let kept = fs::read_to_string(root.join(path)).unwrap();
                    assert!(kept.contains(&format!("{path} changed\n")), "{name}");
                }
            }
        }
    }
}

/// Three levels of merges with two files of the same content. The merge bases have merge bases
/// of their own, and in the merge of those both sides have moved another file to `i`. `i` belongs
/// to the merged base: without it the change of `h` on our side is lost.
#[test]
fn an_equal_file_at_the_new_name_is_in_the_merged_base() {
    const COMMITS: [(&[usize], &str); 13] = [
        (&[], "f g"),
        (&[0], "f h"),
        (&[1], "f i"),
        (&[0], "g k"),
        (&[3], "i k"),
        (&[2, 4], "i"),
        (&[4, 2], "i"),
        (&[6], "j"),
        (&[7], "h* j"),
        (&[5, 8], "h* j"),
        (&[9], "h* j"),
        (&[8, 5], "j"),
        (&[11], "j*"),
    ];
    for program in programs() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        ok(root, &["init", "-q", "-b", "main"]);
        let mut made: Vec<String> = Vec::new();
        for (at, (parents, files)) in COMMITS.iter().enumerate() {
            ok(root, &["read-tree", "--empty"]);
            for file in files.split(' ') {
                let name = file.trim_end_matches('*');
                let line = if name == file { "same" } else { file };
                fs::write(root.join(name), text(&[line])).unwrap();
                ok(root, &["add", name]);
            }
            let tree = ok(root, &["write-tree"]);
            let message = at.to_string();
            let mut args = vec!["commit-tree", tree.trim(), "-m", &message];
            for parent in *parents {
                args.extend(["-p", &made[*parent]]);
            }
            let made_now = ok(root, &args).trim().to_string();
            made.push(made_now);
        }
        ok(root, &["reset", "-q", "--hard", &made[10]]);
        for name in ["f", "g", "i", "k"] {
            let _ = fs::remove_file(root.join(name));
        }
        let out = run(program, root, &["merge", "--no-edit", &made[12]]);
        assert_eq!(out.status.code(), Some(1), "{program}: {out:?}");
        let list = ok(root, &["ls-files", "-s"]);
        let found: Vec<&str> = list.lines().map(|line| &line[48..]).collect();
        assert_eq!(found, ["1\th", "2\th", "0\tj"], "{program}: {out:?}");
        let kept = fs::read_to_string(root.join("h")).unwrap();
        assert_eq!(kept, text(&["h*"]), "{program}");
    }
}
