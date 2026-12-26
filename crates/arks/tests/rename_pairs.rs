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
    let mut args = vec!["diff"];
    args.extend(option.split(' '));
    args.extend(["--name-status", "HEAD~1", "HEAD"]);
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

/// A deleted file has one turn before the files that still exist. After that the best one wins.
#[test]
fn with_copies_a_deleted_file_comes_first_once() {
    let far = || like(170, "z");
    let near = || ("near", like(190, "n"));
    let less = like(166, "k");
    let more = far()[..9 * 176].to_string() + &lines("k", 24);
    for (kept, options, taken, free) in [
        (&less, "-C", "C085 old far", "R085 old far"),
        (&more, "-C", "C088 kept far", "R085 old far"),
    ] {
        let old = [("kept", kept.clone()), ("old", lines("a", 200))];
        let changed = || ("kept", format!("{kept}more\n"));
        let new = [near(), ("far", far()), changed()];
        let expected = format!("{taken}, M kept, R095 old near");
        assert_eq!(pairs(&old, &new, options), expected);
        let new = [("far", far()), changed()];
        assert_eq!(pairs(&old, &new, options), format!("{free}, M kept"));
    }
}

#[test]
fn of_files_with_the_same_content_the_first_with_most_reasons_is_taken() {
    let text = || lines("a", 200);
    let changed = || text() + "more\n";
    // `z` still exists; `a` was deleted.
    let old = [("a", text()), ("z", text())];
    let new = [("n1", text()), ("n2", text()), ("z", changed())];
    assert_eq!(pairs(&old, &new, "-C"), "C100 a n1, R100 a n2, M z");
    // `a` still exists; `z` was deleted.
    let new = [("a", changed()), ("n1", text()), ("n2", text())];
    assert_eq!(pairs(&old, &new, "-C"), "M a, R100 z n1, C100 a n2");
    // The same name is worth as much as being free.
    let old = [("d/n", text()), ("z", text())];
    let new = [("d/n", changed()), ("e/n", text())];
    assert_eq!(pairs(&old, &new, "-C"), "M d/n, C100 d/n e/n, D z");
}

#[test]
fn of_files_that_are_equally_alike_the_same_name_is_taken() {
    let old = [("d/n", lines("a", 200))];
    let new = [("c", like(120, "p")), ("e/n", like(120, "q"))];
    assert_eq!(pairs(&old, &new, "-M"), "A c, R060 d/n e/n");
}

/// Four sources are remembered for each new file. A better one takes the place of the first of
/// the least alike.
#[test]
fn a_new_file_has_four_sources_to_choose_from() {
    let source = |kept, name: &'static str| (name, like(kept, name));
    let new = ["n0", "n1", "n2", "n3", "n4"].map(|name| (name, like(120, "z")));
    let old = ["b", "c", "d", "e", "f"].map(|name| source(120, name));
    let first = "R060 b n0, R060 c n1, R060 d n2, R060 e n3";
    let renames = format!("D f, {first}, A n4");
    assert_eq!(pairs(&old, &new, "-M"), renames);
    let old = [source(110, "b"), source(110, "c"), source(120, "d")];
    let old = [&old[..], &[source(110, "e"), source(120, "f")]].concat();
    let expected = "D b, R060 f n0, R060 d n1, R055 c n2, R055 e n3";
    assert_eq!(pairs(&old, &new[..4], "-M"), expected);
    // One that is not alike enough takes a place too.
    for (kept, first, second) in [
        ([60, 120, 60, 60, 120], "f", "c"),
        ([60, 120, 80, 40, 120], "c", "f"),
    ] {
        let names = ["b", "c", "d", "e", "f"];
        let old = [0, 1, 2, 3, 4].map(|n| source(kept[n], names[n]));
        let expected = format!("D b, D d, D e, R060 {first} n0, R060 {second} n1");
        assert_eq!(pairs(&old, &new[..2], "-M"), expected);
    }
}

/// The last of `-M` and `-C` decides what is looked for and how alike it has to be.
#[test]
fn the_last_option_decides() {
    let old = [("y", lines("a", 200))];
    let new = [("x", like(80, "q"))];
    let (none, renamed) = ("A x, D y", "R040 y x");
    for (options, expected) in [
        ("-M30%", renamed),
        ("-C30%", renamed),
        ("-M70% -C30%", renamed),
        ("-M30% -M", none),
        ("-M30% -C70%", none),
        ("-M30% -C", none),
    ] {
        assert_eq!(pairs(&old, &new, options), expected, "{options}");
    }
    let new = [("x", like(120, "q")), ("y", like(190, "q"))];
    let (none, copied) = ("A x, M y", "C060 y x, M y");
    for (options, expected) in [
        ("-C", copied),
        ("-C -M", none),
        ("-M -C", copied),
        ("--find-copies-harder -M", copied),
    ] {
        assert_eq!(pairs(&old, &new, options), expected, "{options}");
    }
}

#[test]
fn a_changed_line_end_is_not_another_line() {
    let old = [("a/f", lines("a", 200))];
    let new = [("b/x", lines("a", 200).replace('\n', "\r\n"))];
    assert_eq!(pairs(&old, &new, "-M"), "R090 a/f b/x");
}

/// Two commits with renames, one with two files on each side and one with three.
fn limited(root: &Path) {
    let changed = |n: usize| lines(&format!("s{n}"), 60) + "one more\n";
    ok(ARKS, root, &["init", "-q"]);
    ok(ARKS, root, &["config", "core.autocrlf", "false"]);
    let old: Vec<_> = (1..8)
        .map(|n| (format!("s{n}"), lines(&format!("s{n}"), 60)))
        .collect();
    let write = |files: &[(String, String)]| {
        for (name, text) in files {
            fs::write(root.join(name), text).unwrap();
            ok(ARKS, root, &["add", name]);
        }
    };
    write(&old);
    ok(ARKS, root, &["commit", "-q", "-m", "one"]);
    for (message, from, to) in [("two", 1, 4), ("three", 4, 6)] {
        for n in from..to {
            ok(ARKS, root, &["rm", "-q", &format!("s{n}")]);
        }
        write(&Vec::from_iter(
            (from..to).map(|n| (format!("t{n}"), changed(n))),
        ));
        ok(ARKS, root, &["commit", "-q", "-m", message]);
    }
}

/// `-l` and `diff.renameLimit`: what is left out, and one warning at the end.
#[test]
fn a_limit_leaves_out_what_git_leaves_out() {
    let tmp = TempDir::new().unwrap();
    let root = &tmp.path().join("r");
    fs::create_dir(root).unwrap();
    limited(root);
    let skipped = "warning: exhaustive rename detection was skipped due to too many files.\n";
    let modified = "warning: only found copies from modified paths due to too many files.\n";
    let advice = |limit: usize| {
        format!(
            "warning: you may want to set your diff.renameLimit variable to at least {limit} and retry the command.\n"
        )
    };
    let has_git = Command::new("git").arg("--version").output().is_ok();
    for (args, expected) in [
        ("log --name-status -l1", skipped.to_string() + &advice(3)),
        ("log --name-status -l2", skipped.to_string() + &advice(3)),
        ("log --name-status -l3", String::new()),
        (
            "log -C -C --name-status -l2",
            modified.to_string() + &advice(7),
        ),
        (
            "log --reverse -C -C --raw -l2",
            modified.to_string() + &advice(7),
        ),
        ("log --follow --name-status -l1 -- t1", String::new()),
        ("show --stat -l1", skipped.to_string() + &advice(2)),
        ("show -s -l1", skipped.to_string() + &advice(2)),
        (
            "diff --exit-code -l1 HEAD~1 HEAD",
            skipped.to_string() + &advice(2),
        ),
        ("diff --quiet -l1 HEAD~1 HEAD", String::new()),
        ("diff --name-status -l0 HEAD~1 HEAD", String::new()),
        ("diff --name-status -l-1 HEAD~1 HEAD", String::new()),
        (
            "diff-tree -r -M -l1 HEAD~1 HEAD",
            skipped.to_string() + &advice(2),
        ),
        (
            "-c diff.renameLimit=1 diff-tree -r -M HEAD~1 HEAD",
            skipped.to_string() + &advice(2),
        ),
        (
            "diff-index -M -l1 --cached HEAD~1",
            skipped.to_string() + &advice(2),
        ),
        (
            "-c diff.renameLimit=1k diff --name-status HEAD~1 HEAD",
            String::new(),
        ),
        (
            "-c diff.renameLimit=-1 diff --name-status HEAD~1 HEAD",
            String::new(),
        ),
        (
            "-c diff.renameLimit=x diff HEAD~1 HEAD",
            "fatal: bad numeric config value 'x' for 'diff.renamelimit': invalid unit\n".into(),
        ),
        (
            "-c diff.renameLimit=2147483648 diff HEAD~1 HEAD",
            "fatal: bad numeric config value '2147483648' for 'diff.renamelimit': out of range\n"
                .into(),
        ),
    ] {
        let words: Vec<&str> = args.split(' ').collect();
        let mine = run(ARKS, root, &words);
        assert_eq!(String::from_utf8_lossy(&mine.stderr), expected, "{args}");
        if has_git {
            let git = run("git", root, &words);
            assert_eq!(mine, git, "{args}");
        }
    }
    let bad = run(ARKS, root, &["diff", "-lx", "HEAD~1", "HEAD"]);
    assert_eq!(bad.status.code(), Some(129), "{bad:?}");
}
