//! Which deleted file belongs to which new one (#1619).
//!
//! Primary: <https://git-scm.com/docs/gitdiffcore> ("diffcore-rename"),
//! <https://git-scm.com/docs/diff-options> (`-M`, `-C`). The rows are measured with git 2.43.0
//! and 2.56.1.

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
        command.env(format!("GIT_{who}_NAME"), "Rename Tester");
        command.env(format!("GIT_{who}_EMAIL"), "rename@example.com");
    }
    command
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .unwrap()
}

fn ok(program: &str, root: &Path, args: &[&str]) -> String {
    let out = run(program, root, args);
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn lines(word: &str, count: usize) -> String {
    (0..count).map(|n| format!("{word}{n:07}\n")).collect()
}

/// 200 lines, `kept` of them from the text of the old file.
fn like(kept: usize, word: &str) -> String {
    lines("a", kept) + &lines(word, 200 - kept)
}

type Files<'a> = &'a [(&'a str, String)];

fn commit(root: &Path, files: Files) {
    ok(ARKS, root, &["rm", "-r", "-q", "--ignore-unmatch", "."]);
    for (name, text) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        ok(ARKS, root, &["add", name]);
    }
    ok(ARKS, root, &["commit", "-q", "-m", "files"]);
}

fn pairs(old: Files, new: Files, option: &str) -> String {
    let tmp = TempDir::new().unwrap();
    let root = &tmp.path().join("r");
    fs::create_dir(root).unwrap();
    ok(ARKS, root, &["init", "-q"]);
    ok(ARKS, root, &["config", "core.autocrlf", "false"]);
    commit(root, old);
    commit(root, new);
    let args = ["diff", option, "--name-status", "HEAD~1", "HEAD"];
    let shown = |program: &str| {
        let out = ok(program, root, &args).replace('\t', " ");
        out.trim_end().replace('\n', ", ")
    };
    let mine = shown(ARKS);
    if Command::new("git").arg("--version").output().is_ok() {
        assert_eq!(mine, shown("git"), "{option}");
    }
    mine
}

#[test]
fn like_files_are_paired_one_by_one() {
    let text = || lines("a", 200);
    let old = [("a/f", text()), ("a/g", text())];
    let new = [("b/x", text()), ("b/y", text())];
    let both = "R100 a/f b/x, R100 a/g b/y";
    assert_eq!(pairs(&old, &new, "-M"), both);
    assert_eq!(pairs(&old, &new, "-C"), both);

    let old = [("a/x", text()), ("a/y", like(120, "q"))];
    let new = [("b/u", like(199, "r")), ("b/v", like(196, "s"))];
    let both = "R099 a/x b/u, R060 a/y b/v";
    assert_eq!(pairs(&old, &new, "-M"), both);
}

#[test]
fn a_file_that_keeps_its_name_comes_before_a_more_alike_one() {
    let old = [("a/f", lines("a", 200))];
    for (option, kept, expected) in [
        ("-M", 148, "A b/f, R095 a/f b/o"),
        ("-M", 150, "R075 a/f b/f, A b/o"),
        ("-M80%", 170, "A b/f, R095 a/f b/o"),
        ("-M80%", 180, "R090 a/f b/f, A b/o"),
        ("-C", 170, "C085 a/f b/f, R095 a/f b/o"),
    ] {
        let new = [("b/f", like(kept, "x")), ("b/o", like(190, "y"))];
        assert_eq!(pairs(&old, &new, option), expected, "{option} {kept}");
    }
    // Two files have the name.
    let new = [
        ("b/f", like(170, "x")),
        ("b/o", like(190, "y")),
        ("c/f", like(180, "z")),
    ];
    assert_eq!(pairs(&old, &new, "-M"), "A b/f, R095 a/f b/o, A c/f");
}

#[test]
fn with_copies_the_last_use_is_the_rename() {
    let old = [("a/f", lines("a", 200))];
    let new = ["b/a", "b/f", "b/z"].map(|name| (name, lines("a", 200)));
    let copies = "C100 a/f b/a, C100 a/f b/f, R100 a/f b/z";
    assert_eq!(pairs(&old, &new, "-C"), copies);
    assert_eq!(pairs(&old, &new, "-M"), "R100 a/f b/a, A b/f, A b/z");
}

#[test]
fn a_changed_line_end_is_not_another_line() {
    let old = [("a/f", lines("a", 200))];
    let new = [("b/x", lines("a", 200).replace('\n', "\r\n"))];
    assert_eq!(pairs(&old, &new, "-M"), "R090 a/f b/x");
}
