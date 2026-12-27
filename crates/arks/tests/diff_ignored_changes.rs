//! A file whose changes are all ignored has nothing to show, and the exit status of `--exit-code`
//! and `--check` in `diff`, `diff-tree`, `show` and `log`. The attribute `-diff` counts for the
//! patch and for `grep`.
//!
//! Cite: <https://git-scm.com/docs/diff-options> (`-w`, `--ignore-blank-lines`, `-I`,
//! `--exit-code`, `--check`, `--quiet`) and <https://git-scm.com/docs/gitattributes> (`diff`).
//! Every row was measured with git 2.43.0 and 2.56.1; the names (`--raw`, `--name-only`) are left
//! out as 2.56.1 does it.

use std::fs;
use std::path::Path;
use std::process::Command;

fn arks(dir: &Path, args: &str) -> (Option<i32>, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args.split(' '))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com")
            .env(format!("GIT_{who}_DATE"), "1000000000 +0000");
    }
    let out = command.output().unwrap();
    (out.status.code(), String::from_utf8(out.stdout).unwrap())
}

fn ok(dir: &Path, args: &str) -> String {
    let (code, out) = arks(dir, args);
    assert_eq!(code, Some(0), "{args}");
    out
}

fn commit(dir: &Path, files: &[(&str, &str)], subject: &str) {
    for (name, content) in files {
        fs::write(dir.join(name), content).unwrap();
    }
    ok(dir, "add .");
    ok(dir, &format!("commit -qm {subject}"));
}

fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    ok(dir.path(), "init -q -b main");
    ok(dir.path(), "config core.autocrlf false");
    dir
}

/// `1` with the files, `2` with spaces, a blank line and a word changed.
fn changed() -> tempfile::TempDir {
    let dir = repository();
    let old = [("blank", "a\nb\n"), ("space", "a b\n"), ("word", "x\n")];
    commit(dir.path(), &old, "1");
    let new = [("blank", "a\n\nb\n"), ("space", "a  b\n"), ("word", "y\n")];
    commit(dir.path(), &new, "2");
    dir
}

#[test]
fn a_file_with_ignored_changes_only_is_left_out() {
    let dir = changed();
    let at = dir.path();
    let of = |options: &str| ok(at, &format!("diff {options} HEAD~1 HEAD"));
    assert_eq!(of("-w --numstat"), "1\t0\tblank\n1\t1\tword\n");
    // As git 2.56.1; 2.43.0 lists `space` here.
    assert_eq!(of("-w --name-only"), "blank\nword\n");
    assert!(!of("-w").contains("space"));
    let blank = of("--ignore-blank-lines --numstat");
    assert_eq!(blank, "1\t1\tspace\n1\t1\tword\n");
    assert_eq!(
        of("--ignore-blank-lines --name-only"),
        "blank\nspace\nword\n"
    );
    assert_eq!(of("-I^[ax] -Iy --numstat"), "1\t0\tblank\n");
    assert_eq!(ok(at, "diff -I. --shortstat HEAD~1 HEAD -- space"), "");
    // The patch has nothing to show, only the line that sets it off.
    assert_eq!(ok(at, "diff -I. --stat -p HEAD~1 HEAD -- space"), "\n");
    let log = "log -1 --format=%s -w --stat";
    assert!(!ok(at, log).contains("space"));
    let tree = "diff-tree -r -w --numstat HEAD~1 HEAD";
    assert_eq!(ok(at, tree), "1\t0\tblank\n1\t1\tword\n");
}

#[test]
fn an_ignored_line_counts_where_the_patch_shows_it() {
    let dir = repository();
    commit(
        dir.path(),
        &[("f", "x\nc\nd\n"), ("g", "x\n1\n2\n3\n4\n5\n6\n7\n8\nd\n")],
        "1",
    );
    commit(
        dir.path(),
        &[
            ("f", "x1\nc\ne\n"),
            ("g", "x1\n1\n2\n3\n4\n5\n6\n7\n8\ne\n"),
        ],
        "2",
    );
    let numbers = ok(dir.path(), "diff -I^x --numstat HEAD~1 HEAD");
    assert_eq!(numbers, "2\t2\tf\n1\t1\tg\n");
}

#[test]
fn the_exit_status_tells_what_was_found() {
    let dir = changed();
    let at = dir.path();
    for (args, code) in [
        ("diff --exit-code HEAD~1 HEAD", 1),
        ("diff -w --exit-code HEAD~1 HEAD -- space", 0),
        ("diff -w --quiet HEAD~1 HEAD -- space", 0),
        ("diff --quiet HEAD~1 HEAD -- space", 1),
        ("diff-tree -w --exit-code -p HEAD~1 HEAD -- space", 0),
        ("diff-tree --quiet HEAD~1 HEAD", 1),
        ("show --exit-code", 1),
        ("show -s --exit-code", 1),
        ("show -w --exit-code HEAD -- space", 0),
        ("log --exit-code", 1),
        ("log -p --exit-code -1", 1),
        ("log -p -1", 0),
    ] {
        assert_eq!(arks(at, args).0, Some(code), "{args}");
    }
    assert_eq!(arks(at, "diff-tree --quiet HEAD~1 HEAD").1, "");
    // `--quiet` of `show` and `log` leaves the diff out and says nothing about it.
    assert_eq!(ok(at, "show --quiet --format=%s"), "2\n");
    // The first commit with a difference is the last one shown.
    let shown = arks(at, "show --exit-code -s --format=%s HEAD HEAD~1");
    assert_eq!(shown, (Some(1), "2\n".to_string()));
}

#[test]
fn check_finds_a_new_blank_line_at_the_end() {
    let dir = repository();
    commit(
        dir.path(),
        &[("a", "a\n"), ("b", "b\n\n"), ("s", "s\n")],
        "1",
    );
    let new = [
        ("a", "a\n\n"),
        ("b", "b\n\n\n"),
        ("n", "\n\n"),
        ("s", "s \n"),
    ];
    commit(dir.path(), &new, "2");
    let found = "a:2: new blank line at EOF.\nb:2: new blank line at EOF.\n\
                 s:1: trailing whitespace.\n+s \n";
    let checked = (Some(2), found.to_string());
    assert_eq!(arks(dir.path(), "diff --check HEAD~1 HEAD"), checked);
    assert_eq!(arks(dir.path(), "show --check --format="), checked);
    assert_eq!(arks(dir.path(), "diff-tree --check HEAD~1 HEAD"), checked);
    assert_eq!(arks(dir.path(), "diff --check HEAD HEAD~1").0, Some(0));
    let both = "diff --check --exit-code HEAD~1 HEAD";
    assert_eq!(arks(dir.path(), both).0, Some(3));
    // `show` and `log` have one number for both.
    let both = "show --check --exit-code";
    assert_eq!(arks(dir.path(), both).0, Some(2));
}

#[test]
fn the_attribute_makes_a_file_binary() {
    let dir = repository();
    let at = dir.path();
    commit(at, &[(".gitattributes", "t -diff\n"), ("t", "text\n")], "1");
    commit(at, &[("t", "text r\n")], "2");
    assert_eq!(ok(at, "grep text"), "Binary file t matches\n");
    assert_eq!(arks(at, "grep -I text"), (Some(1), String::new()));
    assert_eq!(ok(at, "grep -a text"), "t:text r\n");
    let patch = ok(at, "diff HEAD~1 HEAD");
    assert!(
        patch.ends_with("\nBinary files a/t and b/t differ\n"),
        "{patch}"
    );
    assert_eq!(ok(at, "diff --numstat HEAD~1 HEAD"), "-\t-\tt\n");
}

/// `-s` takes back the formats before it and is lifted by one after it. `-q` of `show` and `log`
/// takes back only the patch that nobody asked for.
#[test]
fn a_format_after_s_is_shown() {
    let dir = repository();
    let at = dir.path();
    commit(at, &[("f", "1\n")], "1");
    commit(at, &[("f", "1\n2\n")], "2");
    let range = "HEAD~1 HEAD";
    for diff in ["diff", "diff-tree"] {
        assert_eq!(ok(at, &format!("{diff} -s --numstat {range}")), "1\t0\tf\n");
        assert_eq!(ok(at, &format!("{diff} --numstat -s {range}")), "");
        assert_eq!(ok(at, &format!("{diff} --name-only -s {range}")), "");
        let patch = ok(at, &format!("{diff} --numstat -s -p {range}"));
        assert!(patch.starts_with("diff --git a/f b/f\n"), "{patch}");
        let both = format!("{diff} -s --name-only {range}");
        assert_eq!(arks(at, &both).0, Some(128));
    }
    for shown in ["show --format=", "log -1 --format="] {
        for quiet in ["-q", "--quiet"] {
            assert_eq!(ok(at, &format!("{shown} {quiet}")), "");
            for formats in [format!("{quiet} --numstat"), format!("--numstat {quiet}")] {
                assert_eq!(ok(at, &format!("{shown} {formats}")), "1\t0\tf\n");
            }
            assert_eq!(ok(at, &format!("{shown} --numstat {quiet} -s")), "");
        }
    }
    assert_eq!(arks(at, "log --oneline --exit-code").0, Some(1));
}

/// What counts as the same line, as blank and as ignored text.
#[test]
fn the_end_of_a_line_and_blanks_follow_git() {
    let numstat = |old: &str, new: &str, options: &str| {
        let dir = repository();
        let at = dir.path();
        commit(at, &[("f", old)], "1");
        commit(at, &[("f", new)], "2");
        ok(at, &format!("diff --numstat {options} HEAD~1 HEAD"))
    };
    let rows = [
        // A missing newline is space at the end of the line.
        ("a", "a\n", "-w", ""),
        ("a", "a\n", "-b", ""),
        ("a", "a\n", "--ignore-space-at-eol", ""),
        ("a", "a\n", "--ignore-cr-at-eol", ""),
        ("a\r", "a\n", "--ignore-cr-at-eol", "1\t1\tf\n"),
        ("a", "a\n", "--ignore-blank-lines", "1\t1\tf\n"),
        // Spaces are blank only where another option ignores them.
        ("a\n", "a\n  \n", "--ignore-blank-lines", "1\t0\tf\n"),
        ("a\n", "a\n\r\n", "--ignore-blank-lines", "1\t0\tf\n"),
        ("a\n", "a\n  \n", "-b --ignore-blank-lines", ""),
        // One of the two has to cover the whole change.
        (
            "a\nb\n",
            "a\n\nx\nb\n",
            "-I^x --ignore-blank-lines",
            "2\t0\tf\n",
        ),
        ("a\nb\n", "a\n\nx\nb\n", "-I^x -I^$", ""),
        // As measured with git, `^$` is found in every line that has an end.
        ("x\n", "y\n", "-I^$", ""),
        ("x", "y", "-I^$", "1\t1\tf\n"),
    ];
    for (old, new, options, shown) in rows {
        assert_eq!(
            numstat(old, new, options),
            shown,
            "{old:?} {new:?} {options}"
        );
    }
}

#[test]
fn a_form_feed_and_a_vertical_tab_are_text() {
    let dir = repository();
    let status = |old: &str, new: &str, options: &str| {
        commit(dir.path(), &[("f", old)], "old");
        fs::write(dir.path().join("f"), new).unwrap();
        let status = arks(dir.path(), &format!("diff --exit-code {options}")).0;
        ok(dir.path(), "commit --allow-empty -qam new");
        status
    };
    let (same, other) = (Some(0), Some(1));
    for (space, want) in [
        (" ", same),
        ("\t", same),
        ("\r", same),
        ("\x0c", other),
        ("\x0b", other),
    ] {
        for options in ["-w", "-b", "--ignore-space-at-eol"] {
            let got = status("a\nb\n", &format!("a{space}\nb\n"), options);
            assert_eq!(got, want, "{space:?} at the end, {options}");
        }
        let got = status("a b\n", &format!("a{space}b\n"), "-b");
        assert_eq!(got, want, "{space:?} between words");
        let alone = format!("a\n{space}\nb\n");
        let got = status("a\nb\n", &alone, "-w --ignore-blank-lines");
        assert_eq!(got, want, "{space:?} alone");
        assert_eq!(status("a\nb\n", &alone, "--ignore-blank-lines"), other);
    }
    // A last line of one character without an end counts as blank, whatever it is. That is the
    // measured result of git 2.43.0 and 2.56.1; the document does not name it.
    commit(dir.path(), &[("f", "a\n")], "old");
    for (last, shown) in [("x", false), ("xy", true), ("x\n", true)] {
        fs::write(dir.path().join("f"), format!("a\n{last}")).unwrap();
        let patch = ok(dir.path(), "diff --ignore-blank-lines");
        assert_eq!(!patch.is_empty(), shown, "{last:?}");
    }
}

/// There the files `.gitattributes` say nothing, the other two places do.
#[test]
fn the_attribute_counts_in_a_bare_repository() {
    let dir = repository();
    let at = dir.path();
    commit(at, &[("t", "a\n")], "1");
    commit(at, &[("t", "b\n")], "2");
    ok(at, "clone -q --bare . bare.git");
    let bare = at.join("bare.git");
    let binary = |args: &str| ok(&bare, args).contains("Binary files a/t and b/t differ\n");
    fs::write(bare.join(".gitattributes"), "t -diff\n").unwrap();
    assert!(!binary("show"));
    fs::write(bare.join("rules"), "t -diff\n").unwrap();
    assert!(binary("-c core.attributesFile=rules show"));
    fs::create_dir_all(bare.join("info")).unwrap();
    fs::write(bare.join("info/attributes"), "t -diff\n").unwrap();
    for args in ["show", "log -p", "diff-tree -p HEAD"] {
        assert!(binary(args), "{args}");
    }
}
