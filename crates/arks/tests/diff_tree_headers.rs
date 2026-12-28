//! Which commits `diff-tree` names, and where a blank line follows the text.
//!
//! Cite: <https://git-scm.com/docs/git-diff-tree> (`-s`, `--always`, `-c`).
//! Every row was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

fn output(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for (who, name) in [("AUTHOR", "abc"), ("COMMITTER", "kim")] {
        command
            .env(format!("GIT_{who}_NAME"), name)
            .env(format!("GIT_{who}_EMAIL"), format!("{name}@example.com"))
            .env(format!("GIT_{who}_DATE"), "1000000000 +0000");
    }
    let out = command.output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

/// `one` adds a file, `two` changes it, `same` changes nothing and `both`
/// merges `same` with `side`, which adds another file.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    let run = |args: &str| output(at, &args.split(' ').collect::<Vec<_>>());
    run("init -q -b main");
    for (name, text) in [("one", "1\n"), ("two", "2\n")] {
        fs::write(at.join("f"), text).unwrap();
        run("add f");
        run(&format!("commit -q -m {name}"));
    }
    run("commit -q --allow-empty -m same");
    run("checkout -q -b side HEAD~1");
    fs::write(at.join("g"), "g\n").unwrap();
    run("add g");
    run("commit -q -m side");
    run("checkout -q main");
    run("merge -q --no-ff -m both side");
    dir
}

fn check(rows: &[(&str, &str)]) {
    let dir = repository();
    for (args, want) in rows {
        let command: Vec<&str> = format!("diff-tree {args}").leak().split(' ').collect();
        assert_eq!(output(dir.path(), &command), *want, "{args}");
    }
}

#[test]
fn a_commit_without_changes_is_named_with_always_only() {
    check(&[
        ("-s --format=%s HEAD~2", "two\n"),
        ("-s --format=%s HEAD~1", ""),
        ("--stat -s --format=%s HEAD~1", ""),
        ("-s --format=%s --always HEAD~1", "same\n"),
        ("-s --format=%s HEAD~3", ""),
        ("-s --format=%s --root HEAD~3", "one\n"),
        ("-s --format=%s --always HEAD~3", "one\n"),
        ("-s --format=%s HEAD", ""),
        ("-s --format=%s --always HEAD", "both\n"),
        ("-s --format=%s HEAD~2 -- nothing", ""),
    ]);
}

#[test]
fn a_blank_line_stands_only_before_changes() {
    check(&[
        ("--name-only --format=%s HEAD~2", "two\n\nf\n"),
        ("--format=%s --always HEAD~1", "same\n"),
        ("-s --raw --format=%s --always HEAD~1", "same\n"),
        ("-s --stat --format=%s --always HEAD", "both\n"),
        ("-p --format=%s --always HEAD~3", "one\n"),
    ]);
}

#[test]
fn a_merge_without_differences_is_named_with_c() {
    check(&[
        ("-c --format=%s HEAD", "both\n\n"),
        ("--cc --format=%s HEAD", "both\n\n"),
        ("-s -c --format=%s HEAD", "both\n"),
        ("-c --no-commit-id HEAD", ""),
    ]);
}

#[test]
fn the_ids_are_whole_unless_abbrev_is_given() {
    let dir = repository();
    let run = |args: &str| output(dir.path(), &args.split(' ').collect::<Vec<_>>());
    let ids = run("rev-parse HEAD HEAD^1 HEAD^2 HEAD^{tree}");
    let ids: Vec<&str> = ids.lines().collect();
    let (id, one, two, tree) = (ids[0], ids[1], ids[2], ids[3]);
    for (args, want) in [
        ("--format=%h", id.to_string()),
        ("--format=%%h", "%h".to_string()),
        ("--format=%+h%-t", format!("\n{id}{tree}")),
        ("--format=%p", format!("{one} {two}")),
        ("--no-abbrev --format=%h", id.to_string()),
        ("--abbrev --format=%h", id[..7].to_string()),
        ("--abbrev=9 --format=%h", id[..9].to_string()),
        ("--abbrev=9 --format=%H", id.to_string()),
    ] {
        let got = run(&format!("diff-tree -s --always {args} HEAD"));
        assert_eq!(got, format!("{want}\n"), "{args}");
    }
    let text = run("diff-tree -s --always --pretty HEAD");
    let merge = format!("commit {id}\nMerge: {one} {two}\n");
    assert!(text.starts_with(&merge), "{text}");
}
