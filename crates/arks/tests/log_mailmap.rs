//! `log` and `show` with a `.mailmap`.
//!
//! Cite: <https://git-scm.com/docs/git-log> (`log.mailmap`, `--mailmap`),
//! <https://git-scm.com/docs/gitmailmap>. Every row was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

fn output(dir: &Path, args: &str) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args.split(' '))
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
    assert!(out.status.success(), "{args}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

/// One commit by `abc`, whom the mailmap calls `New Name <new@example.com>`.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    output(at, "init -q -b main");
    output(at, "commit -q --allow-empty -m one");
    fs::write(
        at.join(".mailmap"),
        "New Name <new@example.com> <abc@example.com>\nBoss <kim@example.com>\n",
    )
    .unwrap();
    dir
}

const OLD: &str = "abc <abc@example.com>\n";
const NEW: &str = "New Name <new@example.com>\n";

#[test]
fn the_mailmap_counts_unless_it_is_turned_off() {
    let dir = repository();
    for (args, want) in [
        ("log", NEW),
        ("show", NEW),
        ("log -g", NEW),
        ("log --mailmap", NEW),
        ("log --no-mailmap", OLD),
        ("show --no-mailmap", OLD),
        ("log --no-mailmap --mailmap", NEW),
        ("-c log.mailmap=false log", OLD),
        ("-c log.mailmap=false show", OLD),
        ("-c log.mailmap=false log --mailmap", NEW),
        ("-c log.mailmap=true log --no-mailmap", OLD),
        // These two know nothing of it.
        ("rev-list --pretty HEAD", OLD),
        ("diff-tree --root --always --pretty HEAD", OLD),
    ] {
        let text = output(dir.path(), args);
        assert!(
            text.contains(&format!("\nAuthor: {want}")),
            "{args}: {text}"
        );
    }
    let text = output(dir.path(), "log --pretty=fuller");
    assert!(text.contains(&format!("\nAuthor:     {NEW}")), "{text}");
    assert!(
        text.contains("\nCommit:     Boss <kim@example.com>\n"),
        "{text}"
    );
    let text = output(dir.path(), "log --pretty=raw");
    assert!(text.contains("\nauthor abc <abc@example.com> "), "{text}");
}

#[test]
fn a_patch_keeps_the_name_of_the_commit() {
    let dir = repository();
    output(dir.path(), "add .mailmap");
    output(dir.path(), "commit -q -m two");
    let text = output(dir.path(), "format-patch --stdout -1");
    assert!(text.contains(&format!("\nFrom: {OLD}")), "{text}");
}

#[test]
fn an_author_is_looked_for_by_the_name_that_is_shown() {
    let dir = repository();
    for (args, found) in [
        ("log --format=%s --author=New", true),
        ("log --format=%s --author=new@example.com", true),
        ("log --format=%s --author=abc", false),
        ("log --format=%s --no-mailmap --author=New", false),
        ("log --format=%s --no-mailmap --author=abc", true),
        ("-c log.mailmap=false log --format=%s --author=abc", true),
        ("rev-list --format=%s --author=New HEAD", false),
        ("rev-list --format=%s --author=abc HEAD", true),
    ] {
        let text = output(dir.path(), args);
        assert_eq!(text.ends_with("one\n"), found, "{args}: {text}");
    }
}

/// The person of the commit by each command, with these lines as `.mailmap`.
#[test]
fn entries_for_one_person_are_put_together() {
    let dir = repository();
    let at = dir.path();
    let old = "abc <abc@example.com>";
    for (lines, want) in [
        (
            "N <abc@example.com>\nO <abc@example.com>",
            "O <abc@example.com>",
        ),
        ("N <abc@example.com>\n<n@x> <abc@example.com>", "N <n@x>"),
        ("N <n@x> <abc@example.com>\nO <abc@example.com>", "O <n@x>"),
        (
            "S <s@x> ABC <Abc@example.com>\nN <abc@example.com>",
            "S <s@x>",
        ),
        ("S <s@x> other <abc@example.com>", old),
        ("# N <abc@example.com>", old),
        ("N # c <abc@example.com>", "N # c <abc@example.com>"),
        ("N <n@x> <abc@example.com> <z@x>", "N <n@x>"),
        ("N < abc@example.com >", old),
    ] {
        fs::write(at.join(".mailmap"), format!("{lines}\n")).unwrap();
        let text = output(at, "log --format=%aN%x20<%aE>");
        assert_eq!(text, format!("{want}\n"), "log: {lines}");
        let text = output(at, "shortlog -se HEAD");
        assert_eq!(text, format!("     1\t{want}\n"), "shortlog: {lines}");
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        command.current_dir(at).env("ARKS_PERSONALITY", "git");
        let out = command.args(["check-mailmap", old]).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(text, format!("{want}\n"), "check-mailmap: {lines}");
    }
}

#[test]
fn a_byte_that_is_no_utf8_spoils_its_own_line_only() {
    let dir = repository();
    let lines = b"L\xe9 <l@example.com>\nN <abc@example.com>\n";
    fs::write(dir.path().join(".mailmap"), lines).unwrap();
    assert_eq!(output(dir.path(), "log --format=%aN"), "N\n");
}

#[test]
fn the_mailmap_can_be_an_object_or_another_file() {
    let dir = repository();
    let at = dir.path();
    fs::create_dir(at.join("sub")).unwrap();
    fs::write(at.join("other"), "Other <abc@example.com>\n").unwrap();
    fs::write(at.join("sub/other"), "Wrong <abc@example.com>\n").unwrap();
    output(at, "add other .mailmap");
    output(at, "commit -q -m two");
    output(at, "clone -q --bare . bare.git");
    for (place, args, want) in [
        ("", "log", "New Name"),
        ("", "-c mailmap.blob=HEAD:other log", "Other"),
        ("", "-c mailmap.blob=HEAD:missing log", "New Name"),
        ("sub", "-c mailmap.file=other log", "Other"),
        ("bare.git", "log", "New Name"),
        ("bare.git", "-c mailmap.blob=HEAD:other log", "Other"),
        ("bare.git", "-c mailmap.blob= log", "abc"),
        ("bare.git", "-c mailmap.file=../other log", "Other"),
    ] {
        let text = output(&at.join(place), &format!("{args} -1 --format=%aN"));
        assert_eq!(text, format!("{want}\n"), "{args} in '{place}'");
    }
}
