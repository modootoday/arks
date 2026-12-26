//! `status` with the options and settings for renames (#1619).
//!
//! Primary: <https://git-scm.com/docs/git-status> (`--renames`, `--find-renames`),
//! <https://git-scm.com/docs/git-config> (`status.renames`, `diff.renames`). The rows are
//! measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Exit code and output.
fn run(program: &str, root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "Rename Tester");
        command.env(format!("GIT_{who}_EMAIL"), "rename@example.com");
    }
    let out = command
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8_lossy(&out.stderr);
    (out.status.code(), text)
}

fn lines(word: &str, count: usize) -> String {
    (0..count).map(|n| format!("{word}{n:07}\n")).collect()
}

/// 200 lines, `kept` of them from `lines("a", 200)`.
fn like(kept: usize, word: &str) -> String {
    lines("a", kept) + &lines(word, 200 - kept)
}

type Files<'a> = &'a [(&'a str, String)];

/// Puts exactly these files into the index.
fn stage(root: &Path, files: Files) {
    let done = run(ARKS, root, &["rm", "-r", "-q", "--ignore-unmatch", "."]);
    assert_eq!(done.0, Some(0), "{done:?}");
    for (name, text) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        assert_eq!(run(ARKS, root, &["add", name]).0, Some(0), "{name}");
    }
}

/// A commit with `old`; `new` is staged.
fn repository(old: Files, new: Files) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    run(ARKS, root, &["init", "-q"]);
    run(ARKS, root, &["config", "core.autocrlf", "false"]);
    stage(root, old);
    assert_eq!(run(ARKS, root, &["commit", "-q", "-m", "one"]).0, Some(0));
    stage(root, new);
    tmp
}

fn has_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

#[test]
fn options_and_settings_choose_what_is_a_rename() {
    let old = [
        ("kept", lines("c", 200)),
        ("less", lines("b", 200)),
        ("old", lines("a", 200)),
    ];
    let new = [
        ("copy", lines("c", 200)),
        ("kept", lines("c", 200) + "more\n"),
        ("moved", like(180, "x")),
        ("other", lines("b", 80) + &lines("y", 120)),
    ];
    let tmp = repository(&old, &new);
    let root = tmp.path();
    let none = "A  copy, M  kept, D  less, A  moved, D  old, A  other";
    let one = "A  copy, M  kept, D  less, R  old -> moved, A  other";
    let both = "A  copy, M  kept, R  old -> moved, R  less -> other";
    let copies = "C  kept -> copy, M  kept, D  less, R  old -> moved, A  other";
    let copies_only = "C  kept -> copy, M  kept, D  less, A  moved, D  old, A  other";
    for (settings, options, expected) in [
        ("", "", one),
        ("", "--no-renames", none),
        ("", "--renames", one),
        ("", "--no-renames --renames", one),
        ("", "--renames --no-renames", none),
        ("", "--find-renames", one),
        ("", "--find-renames=95%", none),
        ("", "--find-renames=30%", both),
        ("", "--find-renames=0", one),
        ("", "--find-renames=x", one),
        ("", "-M95%", none),
        ("", "--find-renames=30% --no-renames", both),
        ("", "--find-renames=30% --find-renames", one),
        ("status.renames=false", "", none),
        ("status.renames=false", "--renames", one),
        ("status.renames=false", "--find-renames=30%", both),
        ("status.renames=copies", "", copies),
        ("status.renames=copy", "", copies),
        ("status.renames=copies", "--renames", one),
        ("status.renames=copies", "--no-renames", none),
        ("status.renames=copies", "--find-renames=95%", copies_only),
        ("diff.renames=false", "", none),
        ("diff.renames=copies", "", copies),
        ("diff.renames=false status.renames=true", "", one),
        ("diff.renames=true status.renames=false", "", none),
    ] {
        let mut args = Vec::new();
        for setting in settings.split_whitespace() {
            args.extend(["-c", setting]);
        }
        args.push("status");
        args.extend(options.split_whitespace());
        for format in ["--porcelain", "--porcelain=v2", "--long"] {
            let args = [&args[..], &[format]].concat();
            let mine = run(ARKS, root, &args);
            assert_eq!(mine.0, Some(0), "{args:?}: {}", mine.1);
            if format == "--porcelain" {
                let shown = mine.1.trim_end().replace('\n', ", ");
                assert_eq!(shown, expected, "{args:?}");
            }
            if has_git() {
                assert_eq!(mine, run("git", root, &args), "{args:?}");
            }
        }
    }
}

#[test]
fn a_setting_that_is_no_boolean_ends_with_an_error() {
    let tmp = repository(&[("a", lines("a", 20))], &[("b", lines("a", 20))]);
    for key in ["status.renames", "diff.renames"] {
        let setting = format!("{key}=bogus");
        let args = ["-c", &setting, "status", "--porcelain", "--no-renames"];
        let mine = run(ARKS, tmp.path(), &args);
        let expected = format!("fatal: bad boolean config value 'bogus' for '{key}'\n");
        assert_eq!(mine, (Some(128), expected));
        if has_git() {
            assert_eq!(mine, run("git", tmp.path(), &args));
        }
    }
}
