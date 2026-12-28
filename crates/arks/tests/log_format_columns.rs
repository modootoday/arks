//! Columns, wrapped text, and the signs `+`, `-` and space in a format.
//!
//! Cite: <https://git-scm.com/docs/pretty-formats> (`%<(…)`, `%>(…)`, `%><(…)`, `%w(…)`,
//! `%+x`, `%-x`, `% x`). Every row was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

fn output(dir: &Path, author: &str, args: &[&str]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env_remove("COLUMNS");
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), author)
            .env(format!("GIT_{who}_EMAIL"), "a@example.com")
            .env(format!("GIT_{who}_DATE"), "1000000000 +0000");
    }
    let out = command.output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

/// The commit has the subject `long subject`, the author `abc`, and a body when one is given.
#[track_caller]
fn check(subject: &str, body: &[&str], rows: &[(&str, &str)]) {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    output(at, "abc", &["init", "-q", "-b", "main"]);
    let commit = ["commit", "-q", "--allow-empty", "-m", subject];
    output(at, "abc", &[&commit[..], body].concat());
    for (format, want) in rows {
        let format = format!("--pretty=format:{format}");
        assert_eq!(
            output(at, "abc", &["log", "-1", &format]),
            *want,
            "{format}"
        );
    }
}

#[test]
fn a_column_fills_up_with_spaces() {
    let rows = [
        ("[%<(15)%s]", "[long subject   ]"),
        ("[%>(15)%s]", "[   long subject]"),
        ("[%><(16)%s]", "[  long subject  ]"),
        ("[%><(6)%an]", "[ abc  ]"),
        ("[%<(6)%s]", "[long subject]"),
        // It is for the next placeholder, not for the text before it.
        ("[%<(6)-%an|%an]", "[-abc   |abc]"),
        ("[%<(6)%%|%an]", "[%|abc   ]"),
        ("[%<(6)%n|%an]", "[\n      |abc]"),
        // Up to a column of the line.
        ("ab%<|(8)%an|", "ababc   |"),
        ("ab%>|(8)%an|", "ab   abc|"),
        ("ab%n%<|(8)%an|", "ab\nabc     |"),
        ("%<|(-70)%an|", "abc       |"),
        // `%>>` takes the spaces before it.
        ("abc   %>>(2)%an|", "abc  abc|"),
        ("abc   %>>|(8)%an|", "abc  abc|"),
        ("abc   %>>(4,trunc)%s|", "abclong ..|"),
    ];
    check("long subject", &[], &rows);
}

#[test]
fn long_text_is_cut_where_the_column_says() {
    let rows = [
        ("[%<(6,trunc)%s]", "[long..]"),
        ("[%<(6,ltrunc)%s]", "[..ject]"),
        ("[%<(6,mtrunc)%s]", "[lo..ct]"),
        ("[%>(6,trunc)%an]", "[   abc]"),
        ("[%<(2,trunc)%s]", "[..]"),
        ("[%<(1,trunc)%s]", "[..]"),
    ];
    check("long subject", &[], &rows);
}

#[test]
fn wide_characters_take_two_columns() {
    let rows = [
        ("[%<(15)%s]", "[Größe 日本 e   ]"),
        ("[%<(9,trunc)%s]", "[Größe 日..]"),
        ("[%<(8,ltrunc)%s]", "[..日本 e]"),
        ("[%<(9,mtrunc)%s]", "[Grö..本 e]"),
        ("%w(8)%s", "Größe\n日本 e"),
    ];
    check("Größe 日本 e", &[], &rows);
    let rows = [
        // The accent has no column of its own.
        ("[%<(6)%s]", "[xe\u{301}y   ]"),
        ("[%<(3,trunc)%s]", "[xe\u{301}y]"),
    ];
    check("xe\u{301}y", &[], &rows);
}

#[test]
fn colours_in_a_text_take_no_column() {
    let rows = [
        ("[%<(6)%s]", "[\u{1b}[31mred\u{1b}[m   ]"),
        ("[%<(2,trunc)%s]", "[\u{1b}[31m..\u{1b}[m]"),
    ];
    check("\u{1b}[31mred\u{1b}[m", &[], &rows);
}

#[test]
fn what_is_no_column_stays_as_text() {
    let rows = [
        ("%<(0)%an", "%<(0)abc"),
        ("%<(-3)%an", "%<(-3)abc"),
        ("%<()%an", "%<()abc"),
        ("%<(9%an", "%<(9abc"),
        ("%<(16385)%an", "%<(16385)abc"),
        ("%<(5,foo)%an|", "%<(5,foo)abc  |"),
        ("%<", "%<"),
        ("%w(a)%an", "%w(a)abc"),
        ("%w(1,2,3,4)%an", "%w(1,2,3,4)abc"),
        ("%w(16385)%an", "%w(16385)abc"),
        ("%Z%an%", "%Zabc%"),
    ];
    check("long subject", &[], &rows);
}

#[test]
fn text_is_wrapped_and_indented() {
    let rows = [
        ("%w(8,2,4)%s", "  long\n    subject"),
        ("%w(11)aaa bbb ccc ddd", "aaa bbb ccc\nddd"),
        ("%w(7,1,2)aaa bbb%n%nccc ddd", " aaa\n  bbb\n\n  ccc\n  ddd"),
        ("%w(20)aaa%nbbb%n- ccc", "aaa bbb\n- ccc"),
        ("%w(7)aaa  bbb   ccc", "aaa \nbbb  \nccc"),
        ("%w(3)long subject", "long\nsubject"),
        // Without a width only the indents are added.
        ("%w(0,2,3)aaa bbb%nccc", "  aaa bbb\n   ccc"),
        ("%w(7,1,2)aaa%n", " aaa\n"),
        ("%w(7,1,2)", ""),
        // The next `%w` ends it.
        ("%w(5)aa bb cc%w()%n%s", "aa bb\ncc\nlong subject"),
        ("aaa %w(5)bbb ccc", "aaa bbb\nccc"),
    ];
    check("long subject", &[], &rows);
}

#[test]
fn signs_add_or_drop_the_line_before_a_text() {
    let body = ["-m", "body"];
    let rows = [
        ("a[%+b]", "a[\nbody\n]"),
        ("a[% b]", "a[ body\n]"),
        ("%n%n%-b|", "\n\nbody\n|"),
        ("%+x41", "\nA"),
        ("%<(6)%+an|", "\nabc   |"),
        ("a%+Z", "aZ"),
        ("%+%an", "abc"),
    ];
    check("long subject", &body, &rows);
    let rows = [
        ("a[%+b]", "a[]"),
        ("a[% b]", "a[]"),
        ("%an%n%n%-b|", "abc|"),
        ("%an%n%-n|", "abc\n\n|"),
    ];
    check("long subject", &[], &rows);
}

#[test]
fn a_name_from_the_mailmap_is_no_format() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    fs::write(at.join(".mailmap"), "5%an <a@example.com>\n").unwrap();
    output(at, "abc", &["init", "-q", "-b", "main"]);
    output(at, "abc", &["commit", "-q", "--allow-empty", "-m", "s"]);
    let format = "--pretty=format:%an|%<(6)%aN|%+cN";
    let got = output(at, "abc", &["log", "-1", format]);
    assert_eq!(got, "abc|5%an  |\n5%an");
    // The option is for the lines of git's own formats.
    for command in [
        "log --no-mailmap",
        "show",
        "rev-list HEAD",
        "diff-tree --root --always HEAD",
    ] {
        let mut args: Vec<&str> = command.split(' ').collect();
        args.push("--format=%cN|");
        let got = output(at, "abc", &args);
        assert!(got.contains("5%an|\n"), "{command}: {got}");
    }
    let got = output(at, "abc", &["shortlog", "--format=%aN|", "HEAD"]);
    assert_eq!(got, "5%an (1):\n      5%an|\n\n");
}

#[test]
fn a_sign_goes_with_the_names_of_refs() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    output(at, "abc", &["init", "-q", "-b", "main"]);
    output(at, "abc", &["commit", "-q", "--allow-empty", "-m", "s"]);
    for (format, want) in [
        ("%s%+d", "s\n (HEAD -> main)"),
        ("%s%n%-D", "s\nHEAD -> main"),
        ("%s% D", "s HEAD -> main"),
    ] {
        let format = format!("--pretty=format:{format}");
        assert_eq!(output(at, "abc", &["log", &format]), want);
        assert_eq!(output(at, "abc", &["show", "-s", &format]), want);
        let listed = output(at, "abc", &["rev-list", &format, "HEAD"]);
        assert!(listed.ends_with(&format!("{want}\n")), "{listed}");
    }
    let got = output(at, "abc", &["shortlog", "--format=%D", "HEAD"]);
    assert_eq!(got, "abc (1):\n      HEAD -> main\n\n");
}

#[test]
fn a_column_of_the_line_counts_the_graph() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    output(at, "abc", &["init", "-q", "-b", "main"]);
    let commit = |name: &str| {
        output(at, "abc", &["commit", "-q", "--allow-empty", "-m", name]);
    };
    commit("one");
    output(at, "abc", &["checkout", "-q", "-b", "side"]);
    commit("two");
    output(at, "abc", &["checkout", "-q", "main"]);
    commit("three");
    output(at, "abc", &["merge", "-q", "-m", "four", "side"]);
    let format = "--format=%s%<|(12)%an|";
    assert_eq!(
        output(at, "abc", &["log", "--graph", format]),
        "*   fourabc |\n|\\  \n| * twoabc  |\n* | threeabc|\n|/  \n* oneabc    |\n"
    );
    // One that counts from the text does not.
    assert_eq!(
        output(at, "abc", &["log", "--graph", "-1", "--format=%<(6)%s|"]),
        "*   four  |\n|\\  \n"
    );
}
