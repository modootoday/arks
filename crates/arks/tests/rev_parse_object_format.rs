//! `rev-parse --show-object-format`.
//!
//! Cite: <https://git-scm.com/docs/git-rev-parse>. Measured with git 2.43.0 and 2.56.1, which
//! differ for `compat` only.

use std::path::Path;
use std::process::{Command, Output};

fn run(dir: &Path, args: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(args.split(' '))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap())
        .output()
        .unwrap()
}

#[test]
fn the_format_of_the_repository_is_printed() {
    let dir = tempfile::tempdir().unwrap();
    for format in ["sha1", "sha256"] {
        let made = run(
            dir.path(),
            &format!("init -q --object-format={format} {format}"),
        );
        assert!(made.status.success(), "{made:?}");
        for (args, want) in [
            ("--show-object-format", "F"),
            ("--show-object-format=storage", "F"),
            ("--show-object-format=input", "F"),
            ("--show-object-format=output", "F"),
            ("--show-object-format --show-object-format=output", "F F"),
            ("--show-object-format --show-prefix", "F "),
            ("--is-inside-work-tree --show-object-format", "true F"),
        ] {
            let out = run(&dir.path().join(format), &format!("rev-parse {args}"));
            let want = format!("{want}\n").replace(' ', "\n").replace('F', format);
            assert_eq!(String::from_utf8(out.stdout).unwrap(), want, "{args}");
            assert_eq!(out.status.code(), Some(0), "{args}");
        }
    }
}

#[test]
fn another_value_and_another_place_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    assert!(run(dir.path(), "init -q r").status.success());
    std::fs::create_dir(dir.path().join("none")).unwrap();
    for (place, mode, words) in [
        (
            "r",
            "=x",
            "fatal: unknown mode for --show-object-format: x\n",
        ),
        ("r", "=", "fatal: unknown mode for --show-object-format: \n"),
        (
            "r",
            "=SHA1",
            "fatal: unknown mode for --show-object-format: SHA1\n",
        ),
        ("none", "", "fatal: not a git repository"),
    ] {
        let args = format!("rev-parse --show-object-format{mode}");
        let out = run(&dir.path().join(place), &args);
        let errors = String::from_utf8(out.stderr).unwrap();
        assert!(errors.starts_with(words), "{args}: {errors}");
        assert_eq!(out.status.code(), Some(128), "{args}");
        assert!(out.stdout.is_empty(), "{args}");
    }
}
