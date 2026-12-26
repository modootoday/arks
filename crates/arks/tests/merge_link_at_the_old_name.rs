//! A side that has a link where the file was, and a file like it under another name, did not
//! rename the file: the name is still there. A file at the name of a link is not a new name.
//!
//! The expected results are those of git 2.43.0 and 2.56.1, which run here too when git is
//! installed. git keeps a file beside a link as `f~<side>`, so versions are compared, not names.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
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

/// Twelve lines. `near` and `edit` change one of them each.
fn text(word: &str) -> String {
    let changed = match word {
        "near" => 12,
        "edit" => 1,
        _ => 0,
    };
    let lines = (1..=12).map(|n| {
        if n == changed {
            word.into()
        } else {
            n.to_string()
        }
    });
    lines.map(|line| format!("{line}\n")).collect()
}

/// What a name holds: `>z` is a link to `z`, `x` an executable file, else the text of `text`.
fn put(root: &Path, files: &str) {
    for name in ["f", "h", "l"] {
        let _ = fs::remove_file(root.join(name));
    }
    for (name, what) in files.split_whitespace().map(|f| f.split_once('=').unwrap()) {
        let path = root.join(name);
        if let Some(target) = what.strip_prefix('>') {
            symlink(target, &path).unwrap();
        } else {
            fs::write(&path, text(what)).unwrap();
            if what == "x" {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    }
    ok(root, &["add", "-A", "."]);
}

fn commit(root: &Path, files: &str) {
    put(root, files);
    let message = format!("files: {files}");
    ok(root, &["commit", "-q", "--allow-empty", "-m", &message]);
}

/// The merged files as in `put`, and in the second list the versions of a conflict: the stage
/// before the text, without the name.
fn index(root: &Path) -> (String, String) {
    let mut merged = Vec::new();
    let mut conflict = Vec::new();
    for line in ok(root, &["ls-files", "-s"]).lines() {
        let (entry, name) = line.split_once('\t').unwrap();
        let [mode, oid, stage] = entry.split(' ').collect::<Vec<_>>()[..] else {
            panic!("{line}");
        };
        if name == "keep" {
            continue;
        }
        let bytes = ok(root, &["cat-file", "blob", oid]);
        let what = match mode {
            "120000" => format!(">{bytes}"),
            "100755" => "x".to_string(),
            _ => {
                let known = ["same", "near", "edit"].into_iter();
                let mut fitting = known.filter(|word| text(word) == bytes);
                fitting.next().unwrap_or("merged").to_string()
            }
        };
        match stage {
            "0" => merged.push(format!("{name}={what}")),
            _ => conflict.push(format!("{stage}{what}")),
        }
    }
    conflict.sort();
    (merged.join(" "), conflict.join(" "))
}

/// A repository with `base` on both branches; `main` is checked out.
fn repository(root: &Path, base: &str) {
    ok(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("keep"), "keep\n").unwrap();
    commit(root, base);
    ok(root, &["branch", "side"]);
}

#[test]
fn a_name_that_is_a_link_now_is_not_renamed() {
    // The base, two sides, the exit code, the merged files, the conflict seen from the first.
    let rows = [
        (
            "f=same",
            "f=>z h=near",
            "f=edit",
            1,
            "h=near",
            "1same 2>z 3edit",
        ),
        (
            "f=same",
            "f=>z h=same",
            "f=edit",
            1,
            "h=same",
            "1same 2>z 3edit",
        ),
        ("f=same", "f=>z h=near", "", 1, "h=near", "1same 2>z"),
        ("f=same", "f=>z h=near", "f=>z", 0, "f=>z h=near", ""),
        ("f=same", "f=>z h=near", "f=same", 0, "f=>z h=near", ""),
        (
            "f=same l=>z",
            "l=near",
            "f=edit l=>z",
            1,
            "l=near",
            "1same 3edit",
        ),
        (
            "f=same l=>z",
            "l=same",
            "f=edit l=>z",
            1,
            "l=same",
            "1same 3edit",
        ),
        // The name is gone, or has an executable file: as with any file.
        ("f=same", "h=near", "f=edit", 0, "h=merged", ""),
        ("f=same", "f=x h=near", "f=edit", 0, "f=merged h=near", ""),
    ];
    for (base, one, other, exit, merged, conflict) in rows {
        for swapped in [false, true] {
            for args in [
                &["merge", "--no-edit", "side"][..],
                &["cherry-pick", "--keep-redundant-commits", "side"],
                &["rebase", "main", "side"],
            ] {
                for program in programs() {
                    let dir = TempDir::new().unwrap();
                    let root = dir.path();
                    repository(root, base);
                    let (ours, theirs) = if swapped { (other, one) } else { (one, other) };
                    commit(root, ours);
                    ok(root, &["checkout", "-q", "side"]);
                    commit(root, theirs);
                    ok(root, &["checkout", "-q", "main"]);
                    let out = run(program, root, args);
                    let name = format!("{program} {args:?} {base}: {ours} | {theirs}: {out:?}");
                    assert_eq!(out.status.code(), Some(exit), "{name}");
                    let mut stages: Vec<String> = conflict
                        .split_whitespace()
                        .map(|version| match (swapped, version.split_at(1)) {
                            (true, ("2", what)) => format!("3{what}"),
                            (true, ("3", what)) => format!("2{what}"),
                            _ => version.to_string(),
                        })
                        .collect();
                    stages.sort();
                    let (found, versions) = index(root);
                    if merged.contains("f=merged") {
                        assert!(found.starts_with("f=x h=near"), "{name}: {found}");
                    } else {
                        assert_eq!(found, merged, "{name}");
                    }
                    assert_eq!(versions, stages.join(" "), "{name}");
                }
            }
        }
    }
}

/// Two branches that merged each other: what each of the two merge bases has, then what the
/// two sides have at the end.
#[test]
fn a_link_in_the_merge_bases() {
    let rows = [
        // One side kept the link, the other did not.
        (
            "f=>z h=near",
            "",
            "f=>z h=near",
            "h=near",
            1,
            "h=near",
            "1same 2>z",
        ),
        ("f=>z h=same", "", "f=>z", "", 1, "", "1same 2>z"),
        ("f=>z h=same", "", "f=>z h=same", "", 1, "", "1same 2>z"),
        // One file, a link in one of the merge bases or in both.
        ("f=>z", "f=edit", "f=>z", "f=edit", 1, "", "1same 2>z 3edit"),
        ("f=>z", "f=>y", "f=>z", "f=>y", 1, "", "1same 2>z 3>y"),
        ("f=>z", "", "f=>z", "", 1, "", "1same 2>z"),
        ("f=>z", "f=x", "f=>z", "f=x", 1, "", "1same 2>z 3x"),
        ("f=x", "f=edit", "f=x", "f=same", 0, "f=same", ""),
    ];
    for (first, second, one, other, exit, merged, conflict) in rows {
        for (at, against, swapped) in [("main", "side", false), ("side", "main", true)] {
            for program in programs() {
                let dir = TempDir::new().unwrap();
                let root = dir.path();
                repository(root, "f=same");
                commit(root, first);
                ok(root, &["checkout", "-q", "side"]);
                commit(root, second);
                let heads = ["main", "side"].map(|b| ok(root, &["rev-parse", b]));
                for (branch, from, files) in [("main", 1, one), ("side", 0, other)] {
                    ok(root, &["checkout", "-q", branch]);
                    let from = heads[from].trim();
                    ok(root, &["merge", "-q", "-s", "ours", "--no-commit", from]);
                    commit(root, files);
                }
                ok(root, &["checkout", "-q", at]);
                let out = run(program, root, &["merge", "--no-edit", against]);
                let name = format!("{program} on {at}, {first} | {second}, {one} | {other}");
                assert_eq!(out.status.code(), Some(exit), "{name}: {out:?}");
                let mut stages: Vec<String> = conflict
                    .split_whitespace()
                    .map(|version| match (swapped, version.split_at(1)) {
                        (true, ("2", what)) => format!("3{what}"),
                        (true, ("3", what)) => format!("2{what}"),
                        _ => version.to_string(),
                    })
                    .collect();
                stages.sort();
                assert_eq!(index(root), (merged.into(), stages.join(" ")), "{name}");
            }
        }
    }
}
