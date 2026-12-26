//! What `merge -q`, `pull -q` and `rebase --apply` say about the files that both sides changed.
//!
//! The expected lines are those of git 2.43.0 and 2.56.1, which run here too when git is
//! installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    command.args(args).current_dir(root);
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "T");
        command.env(format!("GIT_{who}_EMAIL"), "t@example.com");
        command.env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_CONFIG_GLOBAL", root.join("no-config"));
    command.env("GIT_EDITOR", "true");
    command.env("ARKS_PERSONALITY", "git");
    command.output().unwrap()
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output().is_ok();
    let all = ["git", ARKS].into_iter();
    all.filter(|p| git || *p == ARKS).collect()
}

/// Twelve lines, one of them another one.
fn text(line: usize, word: &str) -> String {
    let lines = (1..=12).map(|n| {
        if n == line {
            word.into()
        } else {
            n.to_string()
        }
    });
    lines.map(|l| format!("{l}\n")).collect()
}

/// `main` changes line 2 of `a`, and `side` another line, the same line, or removes the file.
fn repository(root: &Path, side: Option<usize>) {
    ok(root, &["init", "-q", "-b", "main"]);
    let write = |text: String| {
        fs::write(root.join("a"), text).unwrap();
        ok(root, &["add", "a"]);
    };
    write(text(0, ""));
    ok(root, &["commit", "-q", "-m", "base"]);
    ok(root, &["checkout", "-q", "-b", "side"]);
    match side {
        Some(line) => write(text(line, "theirs")),
        None => drop(ok(root, &["rm", "-q", "a"])),
    }
    ok(root, &["commit", "-q", "-m", "side"]);
    ok(root, &["checkout", "-q", "main"]);
    write(text(2, "ours"));
    ok(root, &["commit", "-q", "-m", "ours"]);
}

fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).replace('\r', "\n")
}

const FAILED: &str = "Automatic merge failed; fix conflicts and then commit the result.\n";

#[test]
fn quiet_still_names_the_files() {
    let rows = [
        (Some(11), 0, "Auto-merging a\n"),
        (
            Some(2),
            1,
            "Auto-merging a\nCONFLICT (content): Merge conflict in a\n",
        ),
        (None, 1, "CONFLICT (modify/delete): a deleted in "),
    ];
    for (side, exit, lines) in rows {
        for args in [
            &["merge", "-q", "--no-edit", "side"][..],
            &["pull", "-q", "--no-rebase", "--no-edit", ".", "side"],
        ] {
            for program in programs() {
                let dir = TempDir::new().unwrap();
                let root = dir.path();
                repository(root, side);
                let out = run(program, root, args);
                let name = format!("{program} {args:?} {side:?}: {out:?}");
                assert_eq!(out.status.code(), Some(exit), "{name}");
                assert!(said(&out).starts_with(lines), "{name}");
                assert_eq!(said(&out).ends_with(FAILED), exit == 1, "{name}");
            }
        }
    }
}

/// The files that differ from those the patch was made for: changed, or gone.
#[test]
fn rebase_apply_lists_the_files_of_the_patch() {
    for (side, line) in [(Some(2), "M\ta\n"), (None, "A\ta\n")] {
        for program in programs() {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            repository(root, side);
            let out = run(program, root, &["rebase", "--apply", "side"]);
            assert_eq!(out.status.code(), Some(1), "{program}: {out:?}");
            let expected = format!(
                "Using index info to reconstruct a base tree...\n{line}Falling back to patching"
            );
            assert!(said(&out).contains(&expected), "{program}: {out:?}");
        }
    }
}
