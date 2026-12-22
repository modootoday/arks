//! A merge that changes the file mode changes the file in the work tree too.
//!
//! `merge`, `cherry-pick`, `revert` and `rebase` record the merged mode in the index; the
//! file has to get it as well, or `commit -a` records the old mode again.
//! <https://git-scm.com/docs/git-merge#_description>
//!
//! Each case has a fixed expectation, taken from stock git 2.43.0 (host, advisory), and
//! runs with stock git too when it is installed.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn command(tool: &str, dir: &Path) -> Command {
    let mut c = match tool {
        "arks" => Command::new(env!("CARGO_BIN_EXE_arks")),
        // arks-oracle: stock git is invoked strictly as a test oracle.
        _ => Command::new("git"),
    };
    c.current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

fn tools() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    if git.is_ok_and(|o| o.status.success()) {
        vec!["arks", "git"]
    } else {
        vec!["arks"]
    }
}

fn arks(dir: &Path, args: &[&str]) -> String {
    let out = command("arks", dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "arks {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn commit(dir: &Path, text: &str, mode: u32, message: &str) {
    let f = dir.join("f");
    fs::write(&f, text).unwrap();
    fs::set_permissions(&f, fs::Permissions::from_mode(mode)).unwrap();
    arks(dir, &["add", "f"]);
    arks(dir, &["commit", "-q", "-m", message]);
}

fn executable(dir: &Path) -> bool {
    let mode = fs::metadata(dir.join("f")).unwrap().permissions().mode();
    mode & 0o100 != 0
}

const BASE: &str = "1\n2\n3\n4\n5\n";
const SIDE: &str = "1\n2\n3\n4\n5\nside\n";
const MAIN: &str = "main\n1\n2\n3\n4\n5\n";

/// A repository on `main`; `side` changes the mode, and the content to `side`.
fn repository(from: u32, to: u32, side: &str) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    commit(r, BASE, from, "one");
    arks(r, &["checkout", "-q", "-b", "side"]);
    commit(r, side, to, "side");
    arks(r, &["checkout", "-q", "main"]);
    commit(r, MAIN, from, "main");
    tmp
}

/// The mode reached the file: nothing to commit, and `commit -a` keeps it.
fn check(r: &Path, to: u32, ctx: &str) {
    assert_eq!(executable(r), to == 0o755, "{ctx}");
    assert_eq!(arks(r, &["status", "--porcelain"]), "", "{ctx}");
    let text = fs::read_to_string(r.join("f")).unwrap();
    fs::write(r.join("f"), format!("{text}more\n")).unwrap();
    arks(r, &["commit", "-q", "-a", "-m", "next"]);
    let entry = arks(r, &["ls-tree", "HEAD", "f"]);
    assert!(entry.starts_with(&format!("100{to:o} ")), "{ctx}: {entry}");
}

const BOTH_WAYS: [(u32, u32); 2] = [(0o644, 0o755), (0o755, 0o644)];

#[test]
fn merge_cherry_pick_and_rebase_change_the_file() {
    for (from, to) in BOTH_WAYS {
        for side in [SIDE, BASE] {
            for args in [
                ["merge", "side"],
                ["cherry-pick", "side"],
                ["rebase", "main"],
            ] {
                for tool in tools() {
                    let tmp = repository(from, to, side);
                    let r = tmp.path();
                    if args[0] == "rebase" {
                        arks(r, &["checkout", "-q", "side"]);
                    }
                    let out = command(tool, r).args(args).output().unwrap();
                    let ctx = format!(
                        "{tool} {args:?}, {from:o} to {to:o}: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                    assert_eq!(out.status.code(), Some(0), "{ctx}");
                    check(r, to, &ctx);
                }
            }
        }
    }
}

/// A repository where `side` changes the mode of `f` and nothing else, and `main` another
/// file.
fn mode_alone(from: u32, to: u32) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    commit(r, BASE, from, "one");
    arks(r, &["checkout", "-q", "-b", "side"]);
    commit(r, BASE, to, "side");
    arks(r, &["checkout", "-q", "main"]);
    fs::write(r.join("other"), "x\n").unwrap();
    arks(r, &["add", "other"]);
    arks(r, &["commit", "-q", "-m", "main"]);
    tmp
}

#[test]
fn a_change_of_the_mode_alone_is_merged() {
    for (from, to) in BOTH_WAYS {
        for args in [["merge", "side"], ["cherry-pick", "side"]] {
            for tool in tools() {
                let tmp = mode_alone(from, to);
                let r = tmp.path();
                let out = command(tool, r).args(args).output().unwrap();
                let ctx = format!("{tool} {args:?}, {from:o} to {to:o}");
                assert_eq!(out.status.code(), Some(0), "{ctx}");
                let entry = arks(r, &["ls-tree", "HEAD", "f"]);
                assert!(entry.starts_with(&format!("100{to:o} ")), "{ctx}: {entry}");
                check(r, to, &ctx);
            }
        }
        for tool in tools() {
            let tmp = TempDir::new().unwrap();
            let r = tmp.path();
            arks(r, &["init", "-q", "-b", "main"]);
            commit(r, BASE, to, "one");
            commit(r, BASE, from, "change");
            commit(r, MAIN, from, "later");
            let out = command(tool, r)
                .args(["revert", "--no-edit", "HEAD~1"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(0), "{tool} revert");
            check(r, to, &format!("{tool} revert to {to:o}"));
        }
    }
}

/// The merge would write the file, so an edit there stops it, and nothing changes.
#[test]
fn a_change_of_the_mode_alone_does_not_overwrite_an_edit() {
    for (args, code) in [(["merge", "side"], 2), (["cherry-pick", "side"], 128)] {
        for tool in tools() {
            let tmp = mode_alone(0o644, 0o755);
            let r = tmp.path();
            let head = arks(r, &["rev-parse", "HEAD"]);
            fs::write(r.join("f"), "edited\n").unwrap();
            let out = command(tool, r).args(args).output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(code), "{tool} {args:?}: {stderr}");
            assert!(
                stderr.contains("would be overwritten by merge:"),
                "{stderr}"
            );
            assert_eq!(fs::read_to_string(r.join("f")).unwrap(), "edited\n");
            assert_eq!(arks(r, &["rev-parse", "HEAD"]), head, "{tool} {args:?}");
        }
    }
}

/// One side deletes the file, the other changes its mode: a conflict, and the file stays
/// with the changed mode.
#[test]
fn a_change_of_the_mode_against_a_deletion_is_a_conflict() {
    for deleted_here in [true, false] {
        for tool in tools() {
            let tmp = TempDir::new().unwrap();
            let r = tmp.path();
            arks(r, &["init", "-q", "-b", "main"]);
            commit(r, BASE, 0o644, "one");
            arks(r, &["branch", "side"]);
            let (keeps, deletes) = if deleted_here {
                ("side", "main")
            } else {
                ("main", "side")
            };
            arks(r, &["checkout", "-q", deletes]);
            arks(r, &["rm", "-q", "f"]);
            arks(r, &["commit", "-q", "-m", "delete"]);
            arks(r, &["checkout", "-q", keeps]);
            commit(r, BASE, 0o755, "mode");
            arks(r, &["checkout", "-q", "main"]);
            let out = command(tool, r).args(["merge", "side"]).output().unwrap();
            let ctx = format!("{tool}, deleted here: {deleted_here}");
            assert_eq!(out.status.code(), Some(1), "{ctx}");
            assert_eq!(
                arks(r, &["ls-files", "-u", "f"]).lines().count(),
                2,
                "{ctx}"
            );
            assert_eq!(fs::read_to_string(r.join("f")).unwrap(), BASE, "{ctx}");
            assert!(executable(r), "{ctx}");
        }
    }
}

/// Both sides add the same file with different modes: a conflict, and our mode stays.
#[test]
fn a_file_added_with_two_modes_is_a_conflict() {
    for verb in ["merge", "cherry-pick"] {
        for tool in tools() {
            let tmp = TempDir::new().unwrap();
            let r = tmp.path();
            arks(r, &["init", "-q", "-b", "main"]);
            fs::write(r.join("other"), "x\n").unwrap();
            arks(r, &["add", "other"]);
            arks(r, &["commit", "-q", "-m", "one"]);
            arks(r, &["checkout", "-q", "-b", "side"]);
            commit(r, BASE, 0o644, "side");
            arks(r, &["checkout", "-q", "main"]);
            commit(r, BASE, 0o755, "main");
            let out = command(tool, r).args([verb, "side"]).output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert_eq!(out.status.code(), Some(1), "{tool} {verb}: {stdout}");
            assert!(
                stdout.starts_with("CONFLICT (add/add): Merge conflict in f\n"),
                "{tool} {verb}: {stdout}"
            );
            let unmerged = arks(r, &["ls-files", "-u", "f"]);
            assert_eq!(unmerged.lines().count(), 2, "{tool} {verb}: {unmerged}");
            assert_eq!(fs::read_to_string(r.join("f")).unwrap(), BASE);
            assert!(executable(r), "{tool} {verb}");
        }
    }
}

#[test]
fn revert_changes_the_file_back() {
    for (from, to) in BOTH_WAYS {
        for tool in tools() {
            let tmp = TempDir::new().unwrap();
            let r = tmp.path();
            arks(r, &["init", "-q", "-b", "main"]);
            commit(r, BASE, to, "one");
            commit(r, SIDE, from, "change");
            commit(r, &format!("main\n{SIDE}"), from, "later");
            let out = command(tool, r)
                .args(["revert", "--no-edit", "HEAD~1"])
                .output()
                .unwrap();
            let ctx = format!("{tool}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(out.status.code(), Some(0), "{ctx}");
            check(r, to, &ctx);
        }
    }
}

#[test]
fn a_conflict_changes_the_file_mode_too() {
    for (from, to) in BOTH_WAYS {
        for args in [
            ["merge", "side"],
            ["cherry-pick", "side"],
            ["rebase", "main"],
        ] {
            for tool in tools() {
                let tmp = repository(from, to, "S\n2\n3\n4\n5\n");
                let r = tmp.path();
                commit(r, "M\n2\n3\n4\n5\n", from, "same line");
                if args[0] == "rebase" {
                    arks(r, &["checkout", "-q", "side"]);
                }
                let out = command(tool, r).args(args).output().unwrap();
                assert_eq!(out.status.code(), Some(1), "{tool} {args:?}");
                assert_eq!(executable(r), to == 0o755, "{tool} {args:?} {to:o}");
            }
        }
    }
}

/// A repository whose `f` is binary on `main`; one side changes the content, the other
/// makes the file executable.
fn binary(executable_on_main: bool) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    commit(r, "a\0base\n", 0o644, "one");
    arks(r, &["checkout", "-q", "-b", "side"]);
    let (main, side) = (("a\0base\n", 0o755), ("a\0new\n", 0o644));
    let (main, side) = if executable_on_main {
        (main, side)
    } else {
        (side, main)
    };
    commit(r, side.0, side.1, "side");
    arks(r, &["checkout", "-q", "main"]);
    commit(r, main.0, main.1, "main");
    tmp
}

/// The mode of a binary file from one side and the content from the other.
#[test]
fn a_change_of_the_mode_and_of_binary_content_are_merged() {
    for executable_on_main in [true, false] {
        for verb in ["merge", "cherry-pick"] {
            for tool in tools() {
                let tmp = binary(executable_on_main);
                let r = tmp.path();
                let out = command(tool, r).args([verb, "side"]).output().unwrap();
                let ctx = format!("{tool} {verb}, main executable: {executable_on_main}");
                assert_eq!(out.status.code(), Some(0), "{ctx}");
                assert_eq!(fs::read(r.join("f")).unwrap(), b"a\0new\n", "{ctx}");
                assert!(executable(r), "{ctx}");
                assert_eq!(arks(r, &["status", "--porcelain"]), "", "{ctx}");
            }
        }
    }
}

/// One side points a link elsewhere, the other deletes it: the link stays in the work tree.
#[test]
fn a_link_that_one_side_deleted_stays_a_link() {
    for deleted_on_main in [true, false] {
        for verb in ["merge", "cherry-pick"] {
            for tool in tools() {
                let tmp = TempDir::new().unwrap();
                let r = tmp.path();
                let link = |target: &str| {
                    let _ = fs::remove_file(r.join("l"));
                    std::os::unix::fs::symlink(target, r.join("l")).unwrap();
                    arks(r, &["add", "l"]);
                    arks(r, &["commit", "-q", "-m", target]);
                };
                let delete = || {
                    arks(r, &["rm", "-q", "l"]);
                    arks(r, &["commit", "-q", "-m", "delete"]);
                };
                arks(r, &["init", "-q", "-b", "main"]);
                fs::write(r.join("keep"), "k\n").unwrap();
                arks(r, &["add", "keep"]);
                link("one");
                arks(r, &["checkout", "-q", "-b", "side"]);
                if deleted_on_main {
                    link("two")
                } else {
                    delete()
                }
                arks(r, &["checkout", "-q", "main"]);
                if deleted_on_main {
                    delete()
                } else {
                    link("two")
                }
                let out = command(tool, r).args([verb, "side"]).output().unwrap();
                let ctx = format!("{tool} {verb}, deleted on main: {deleted_on_main}");
                assert!(!out.status.success(), "{ctx}");
                let target = fs::read_link(r.join("l"));
                assert_eq!(target.unwrap(), Path::new("two"), "{ctx}");
            }
        }
    }
}

/// One side has a link where the other changed the file, its mode, or the link: a conflict,
/// and the text of a link never ends up in a file.
#[test]
fn a_link_is_not_merged_with_a_file() {
    enum Change {
        Link(&'static str),
        File(&'static str, u32),
    }
    use Change::{File, Link};
    let put = |r: &Path, change: &Change| {
        let f = r.join("f");
        let _ = fs::remove_file(&f);
        match change {
            Link(target) => std::os::unix::fs::symlink(target, &f).unwrap(),
            File(text, mode) => {
                fs::write(&f, text).unwrap();
                fs::set_permissions(&f, fs::Permissions::from_mode(*mode)).unwrap();
            }
        }
        arks(r, &["add", "f"]);
        arks(r, &["commit", "-q", "-m", "change"]);
    };
    let cases = [
        (File(BASE, 0o644), File(BASE, 0o755), Link("target")),
        (File(BASE, 0o644), Link("target"), File(BASE, 0o755)),
        (File(BASE, 0o644), File(SIDE, 0o644), Link("target")),
        (File(BASE, 0o644), Link("target"), File(SIDE, 0o644)),
        (Link("one"), Link("two"), Link("three")),
    ];
    for (n, (base, ours, theirs)) in cases.iter().enumerate() {
        for verb in ["merge", "cherry-pick"] {
            for tool in tools() {
                let tmp = TempDir::new().unwrap();
                let r = tmp.path();
                arks(r, &["init", "-q", "-b", "main"]);
                put(r, base);
                arks(r, &["checkout", "-q", "-b", "side"]);
                put(r, theirs);
                arks(r, &["checkout", "-q", "main"]);
                put(r, ours);
                let out = command(tool, r).args([verb, "side"]).output().unwrap();
                let ctx = format!("{tool} {verb}, case {n}");
                assert!(!out.status.success(), "{ctx}");
                assert_ne!(arks(r, &["ls-files", "-u"]), "", "{ctx}");
                if fs::read_link(r.join("f")).is_err() {
                    let text = fs::read_to_string(r.join("f")).unwrap();
                    assert!([BASE, SIDE].contains(&&*text), "{ctx}: {text}");
                }
            }
        }
    }
}
