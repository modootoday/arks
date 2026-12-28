//! Names in an index of version 4.
//!
//! Format: <https://git-scm.com/docs/gitformat-index>, "Index entry".

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(dir: &Path, line: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(line.split_whitespace())
        .stdin(Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap()
}

fn ok(dir: &Path, line: &str) -> String {
    let out = run(dir, line);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{line}: {error}");
    String::from_utf8(out.stdout).unwrap()
}

/// Version 4 stores what a name does not share with the one before it, counted in bytes: the
/// shared part can end inside of a character of two, three or four bytes.
#[test]
fn names_of_version_4_can_differ_inside_a_character() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok(dir, "init -q -b main");
    ok(dir, "config core.precomposeUnicode true");
    let names = [
        "\u{e8}",
        "\u{e9}",
        "\u{ac00}",
        "\u{ac01}",
        "\u{1f600}",
        "\u{1f601}",
    ];
    fs::write(dir.join("ab"), "1").unwrap();
    ok(dir, "add ab");
    ok(dir, "update-index --index-version 4");
    for name in names {
        fs::write(dir.join(name), "1").unwrap();
    }
    ok(dir, "add .");
    assert_eq!(fs::read(dir.join(".git/index")).unwrap()[7], 4);
    // With `-z`: how a name is quoted does not matter here.
    let all = format!("ab\0{}\0", names.join("\0"));
    assert_eq!(ok(dir, "ls-files -z"), all);
    fs::write(dir.join(names[3]), "edited").unwrap();
    let changed = ok(dir, "diff --name-only -z");
    assert_eq!(changed, format!("{}\0", names[3]));
    ok(dir, "commit -q -a -m x");
    assert_eq!(ok(dir, "status --porcelain"), "");
}
