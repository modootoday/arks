//! `pack-redundant` names packs for `xargs rm`: never one that is still needed (#1965).
//!
//! Cite: <https://git-scm.com/docs/git-pack-redundant>. Every code was measured with git 2.43.0
//! and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

/// The program in `dir`, without the settings of the machine: its code, output and errors.
fn arks(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_NAME"), "n")))
        .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_EMAIL"), "n@example.invalid")))
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let (code, output, errors) = arks(dir, args);
    assert_eq!(code, Some(0), "{args:?}: {errors}");
    output
}

/// A repository with `packs` packs, each with a commit that no other pack has.
fn repository(dir: &Path, packs: usize) {
    ok(dir, &["init", "-q", "-b", "main"]);
    for n in 0..packs {
        fs::write(dir.join(format!("f{n}")), format!("{n}\n")).unwrap();
        ok(dir, &["add", "."]);
        ok(dir, &["commit", "-qm", "c"]);
        ok(dir, &["repack", "-dq"]);
    }
}

#[test]
fn without_the_option_no_pack_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    repository(dir, 3);
    for (args, expected) in [
        ("", 128),
        ("--all", 128),
        ("--all --verbose", 128),
        ("--all --alt-odb", 128),
        ("nosuch", 128),
        ("--bogus", 129),
        ("--all --al", 129),
        ("--all -q", 129),
        ("--all --i-still-use-this=1", 129),
        ("--i-still-use-this --all --no-verbose", 129),
        ("--i-still-use-this", 128),
        ("--i-still-use-this nosuch", 128),
        ("--i-still-use-this -- --all", 128),
    ] {
        let words = args.split(' ').filter(|word| !word.is_empty());
        let words: Vec<&str> = ["pack-redundant"].into_iter().chain(words).collect();
        let (code, output, errors) = arks(dir, &words);
        assert_eq!((code, output.as_str()), (Some(expected), ""), "{args}");
        let refused = errors.contains("fatal: refusing to run without --i-still-use-this\n");
        let expected = expected == 128 && !args.contains("--i-still-use-this");
        assert_eq!(refused, expected, "{args}: {errors}");
    }
}

#[test]
fn packs_that_are_all_needed_are_not_named() {
    for packs in [0, 1, 3] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        repository(dir, packs);
        let (code, output, errors) = arks(dir, &["pack-redundant", "--all", "--i-still-use-this"]);
        assert_eq!(output, "", "{packs} packs");
        if packs == 0 {
            assert_eq!(
                (code, errors.as_str()),
                (Some(128), "fatal: Zero packs found!\n")
            );
        }
    }
}
