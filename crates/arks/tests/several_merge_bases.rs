//! Two commits with two merge bases, and two with none: `diff --merge-base`, `diff-tree` and
//! `diff-index --merge-base`, `diff A...B` and `rev-parse A...B`.
//!
//! Cite: <https://git-scm.com/docs/git-diff> (`--merge-base`, `<commit>...<commit>`) and
//! <https://git-scm.com/docs/gitrevisions> (`<rev1>...<rev2>`). Every row was measured with git
//! 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

/// Exit status, standard output and standard error.
fn arks(dir: &Path, args: &str) -> (Option<i32>, String, String) {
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
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(dir: &Path, args: &str) -> String {
    let (code, out, errors) = arks(dir, args);
    assert_eq!(code, Some(0), "{args}: {errors}");
    out
}

/// `x` and `y` have merged each other's first commit; `lone` has no commit of theirs.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    let commit = |name: &str| {
        fs::write(at.join(name), name).unwrap();
        ok(at, &format!("add {name}"));
        ok(at, &format!("commit -qm {name}"));
    };
    ok(at, "init -q -b main");
    commit("base");
    ok(at, "checkout -q -b x");
    commit("fx");
    ok(at, "checkout -q -b y main");
    commit("fy");
    ok(at, "merge -q -m yx x");
    ok(at, "checkout -q x");
    ok(at, "merge -q -m xy y~1");
    ok(at, "checkout -q --orphan lone");
    commit("alone");
    ok(at, "checkout -q x");
    dir
}

#[test]
fn the_option_merge_base_needs_exactly_one() {
    let dir = repository();
    for command in [
        "diff --merge-base x y",
        "diff --merge-base y",
        "diff --cached --merge-base y",
        "diff-tree --merge-base x y",
        "diff-index --merge-base y",
        "diff-index --cached --merge-base y",
    ] {
        let several = "fatal: multiple merge bases found\n".into();
        assert_eq!(
            arks(dir.path(), command),
            (Some(128), String::new(), several),
            "{command}"
        );
        let none = "fatal: no merge base found\n".into();
        let command = command.replace('y', "lone");
        assert_eq!(
            arks(dir.path(), &command),
            (Some(128), String::new(), none),
            "{command}"
        );
    }
    assert_eq!(
        ok(dir.path(), "diff --merge-base --name-only main x"),
        "fx\nfy\n"
    );
}

#[test]
fn a_range_with_three_dots_takes_the_first_and_says_so() {
    let dir = repository();
    let bases = ok(dir.path(), "merge-base --all x y");
    let first = bases.lines().next().unwrap();
    let warning = format!("warning: x...y: multiple merge bases, using {first}\n");
    let want = ok(dir.path(), &format!("diff --name-only {first} y"));
    let got = arks(dir.path(), "diff --name-only x...y");
    assert_eq!(got, (Some(0), want, warning));
    let none = "fatal: x...lone: no merge base\n".into();
    let got = arks(dir.path(), "diff --name-only x...lone");
    assert_eq!(got, (Some(128), String::new(), none));
}

#[test]
fn rev_parse_names_every_merge_base() {
    let dir = repository();
    let bases = ok(dir.path(), "merge-base --all x y");
    let mut want = ok(dir.path(), "rev-parse y x");
    assert_eq!(bases.lines().count(), 2);
    for base in bases.lines() {
        want += &format!("^{base}\n");
    }
    assert_eq!(ok(dir.path(), "rev-parse x...y"), want);
}
