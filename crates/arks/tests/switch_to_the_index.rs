//! `checkout`, `merge` and `reset --keep` to a commit whose files the index has already:
//! git-checkout(1), git-merge(1), git-reset(1). Each case has fixed values, and is compared with
//! stock git where that is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Index Tester")
        .env("GIT_AUTHOR_EMAIL", "index@example.com")
        .env("GIT_COMMITTER_NAME", "Index Tester")
        .env("GIT_COMMITTER_EMAIL", "index@example.com")
        .output()
        .expect("spawn")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// The programs that a case runs with: arks, and git where it is installed.
fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    let mut programs = vec![ARKS];
    programs.extend(git.is_ok_and(|out| out.status.success()).then_some("git"));
    programs
}

/// `main` has `b` and `x`. `side` changes `b`, adds `new` and removes `x`.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("b"), "b\n").unwrap();
    fs::write(root.join("x"), "x\n").unwrap();
    ok(root, &["add", "b", "x"]);
    ok(root, &["commit", "-qm", "one"]);
    ok(root, &["checkout", "-q", "-b", "side"]);
    fs::write(root.join("b"), "side\n").unwrap();
    fs::write(root.join("new"), "n\n").unwrap();
    ok(root, &["rm", "-q", "x"]);
    ok(root, &["add", "b", "new"]);
    ok(root, &["commit", "-qm", "two"]);
    ok(root, &["checkout", "-q", "main"]);
    dir
}

/// Put what `side` has into the index.
fn stage_the_target(root: &Path) {
    fs::write(root.join("b"), "side\n").unwrap();
    fs::write(root.join("new"), "n\n").unwrap();
    ok(root, &["add", "b", "new"]);
    ok(root, &["rm", "-q", "--cached", "x"]);
}

fn file(root: &Path, name: &str) -> Option<String> {
    fs::read_to_string(root.join(name)).ok()
}

fn error_of(out: &Output) -> String {
    let text = String::from_utf8_lossy(&out.stderr);
    text.replace(" (TOCTOU-003)", "")
}

#[test]
fn edits_stay_in_the_files() {
    let commands: [&[&str]; 7] = [
        &["checkout", "side"],
        &["switch", "side"],
        &["checkout", "-b", "n", "side"],
        &["checkout", "--detach", "side"],
        &["merge", "side"],
        &["merge", "--ff-only", "side"],
        &["reset", "--keep", "side"],
    ];
    for program in programs() {
        for args in commands {
            let dir = repository();
            let root = dir.path();
            stage_the_target(root);
            fs::remove_file(root.join("x")).unwrap();
            fs::write(root.join("b"), "side\nmine\n").unwrap();
            fs::write(root.join("new"), "n\nmine\n").unwrap();
            let out = run(program, root, args);
            let case = format!("{program} {args:?}");
            assert_eq!(out.status.code(), Some(0), "{case}: {}", error_of(&out));
            assert_eq!(file(root, "b").as_deref(), Some("side\nmine\n"), "{case}");
            assert_eq!(file(root, "new").as_deref(), Some("n\nmine\n"), "{case}");
            assert_eq!(file(root, "x"), None, "{case}");
            let status = ok(root, &["status", "--porcelain"]);
            assert_eq!(status.trim_start(), "M b\n M new", "{case}");
            let head = ok(root, &["rev-parse", "HEAD"]);
            assert_eq!(head, ok(root, &["rev-parse", "side"]), "{case}");
        }
    }
}

#[test]
fn a_file_that_the_target_removes() {
    for program in programs() {
        for (args, what, act) in [
            (["checkout", "side"], "checkout", "switch branches"),
            (["merge", "side"], "merge", "merge"),
        ] {
            let dir = repository();
            let root = dir.path();
            ok(root, &["rm", "-q", "--cached", "x"]);
            let out = run(program, root, &args);
            let case = format!("{program} {args:?}");
            assert_eq!(out.status.code(), Some(1), "{case}");
            let words = format!(
                "error: The following untracked working tree files would be removed by {what}:\n\
                 \tx\nPlease move or remove them before you {act}.\nAborting\n"
            );
            assert_eq!(error_of(&out), words, "{case}");
            assert_eq!(file(root, "b").as_deref(), Some("b\n"), "{case}");
            assert_eq!(file(root, "new"), None, "{case}");
            assert_eq!(ok(root, &["status", "--porcelain"]), "D  x\n?? x", "{case}");

            // An ignored file is not in the way, and stays.
            fs::create_dir_all(root.join(".git/info")).unwrap();
            fs::write(root.join(".git/info/exclude"), "x\n").unwrap();
            let out = run(program, root, &args);
            assert_eq!(out.status.code(), Some(0), "{case}: {}", error_of(&out));
            assert_eq!(file(root, "x").as_deref(), Some("x\n"), "{case}");
            assert_eq!(file(root, "b").as_deref(), Some("side\n"), "{case}");
            assert_eq!(ok(root, &["status", "--porcelain"]), "", "{case}");
        }
    }
}

#[test]
fn reset_keep_and_a_file_that_the_target_removes() {
    let keep = ["reset", "--keep", "side"];
    for program in programs() {
        let dir = repository();
        let root = dir.path();
        ok(root, &["rm", "-q", "--cached", "x"]);
        let refused = |what: &str| {
            // The files are as old as the index: what the index notes of them must be new.
            run(program, root, &["update-index", "-q", "--refresh"]);
            let out = run(program, root, &keep);
            let words =
                format!("error: {what}\nfatal: Could not reset index file to revision 'side'.\n");
            assert_eq!((out.status.code(), error_of(&out)), (Some(128), words));
            assert_eq!(file(root, "b").as_deref(), Some("b\n"), "{program}");
        };
        refused("Untracked working tree file 'x' would be removed by merge.");
        fs::remove_file(root.join("x")).unwrap();
        fs::create_dir(root.join("x")).unwrap();
        fs::write(root.join("x/u"), "mine\n").unwrap();
        refused("Updating 'x' would lose untracked files in it");
        assert_eq!(file(root, "x/u").as_deref(), Some("mine\n"), "{program}");

        // An ignored file is not in the way, and stays.
        fs::create_dir_all(root.join(".git/info")).unwrap();
        fs::write(root.join(".git/info/exclude"), "x\n").unwrap();
        let out = run(program, root, &keep);
        assert_eq!(out.status.code(), Some(0), "{program}: {}", error_of(&out));
        assert_eq!(file(root, "x/u").as_deref(), Some("mine\n"), "{program}");
        assert_eq!(file(root, "b").as_deref(), Some("side\n"), "{program}");
    }
}

#[test]
fn all_that_is_in_the_way_is_named() {
    for program in programs() {
        let dir = repository();
        let root = dir.path();
        ok(root, &["rm", "-q", "x"]);
        fs::create_dir(root.join("x")).unwrap();
        fs::write(root.join("x/u"), "mine\n").unwrap();
        fs::write(root.join("b"), "mine\n").unwrap();
        fs::write(root.join("new"), "mine\n").unwrap();
        let out = run(program, root, &["checkout", "side"]);
        assert_eq!(out.status.code(), Some(1), "{program}");
        let words = "error: Your local changes to the following files would be overwritten by checkout:\n\
                     \tb\nPlease commit your changes or stash them before you switch branches.\n\
                     error: Updating the following directories would lose untracked files in them:\n\
                     \tx\n\n\
                     error: The following untracked working tree files would be overwritten by checkout:\n\
                     \tnew\nPlease move or remove them before you switch branches.\nAborting\n";
        assert_eq!(error_of(&out), words, "{program}");
        for name in ["x/u", "b", "new"] {
            assert_eq!(
                file(root, name).as_deref(),
                Some("mine\n"),
                "{program} {name}"
            );
        }
    }
}

/// Each command that goes to `side`, and what it ends with when it refuses.
const TO_SIDE: [(&[&str], i32); 4] = [
    (&["switch", "side"], 1),
    (&["merge", "--ff-only", "side"], 1),
    (&["pull", "-q", ".", "side"], 1),
    (&["reset", "--keep", "side"], 128),
];

/// The text of the file, whether it is ignored, and `core.ignoreCase`: with it git knows the file
/// from the index, and one without an edit is not in the way.
const ROWS: [(&str, bool, &str); 6] = [
    ("t\n", false, "false"),
    ("t\nmine\n", false, "false"),
    ("t\nmine\n", true, "false"),
    ("t\n", false, "true"),
    ("t\nmine\n", false, "true"),
    ("t\nmine\n", true, "true"),
];

#[test]
fn a_file_in_the_place_of_a_directory_of_the_old_commit() {
    for program in programs() {
        for (args, code) in TO_SIDE {
            for (text, is_ignored, ignore_case) in ROWS {
                let dir = TempDir::new().unwrap();
                let root = dir.path();
                ok(root, &["init", "-q", "-b", "main"]);
                ok(root, &["config", "core.ignoreCase", ignore_case]);
                fs::create_dir(root.join("d")).unwrap();
                fs::write(root.join("d/x"), "x\n").unwrap();
                fs::write(root.join("k"), "k\n").unwrap();
                ok(root, &["add", "d/x", "k"]);
                ok(root, &["commit", "-qm", "one"]);
                ok(root, &["checkout", "-q", "-b", "side"]);
                ok(root, &["rm", "-q", "d/x"]);
                fs::write(root.join("d"), "t\n").unwrap();
                ok(root, &["add", "d"]);
                ok(root, &["commit", "-qm", "two"]);
                ok(root, &["checkout", "-q", "main"]);
                // The index has the target already, and `d` may have an edit on top.
                ok(root, &["rm", "-q", "d/x"]);
                fs::write(root.join("d"), "t\n").unwrap();
                ok(root, &["add", "d"]);
                fs::write(root.join("d"), text).unwrap();
                if is_ignored {
                    fs::write(root.join(".git/info/exclude"), "d\n").unwrap();
                }
                let before = ok(root, &["rev-parse", "HEAD"]);
                let out = run(program, root, args);
                let case = format!("{program} {args:?} {text:?} {is_ignored} {ignore_case}");
                let words = error_of(&out);
                let goes_on = is_ignored || (ignore_case == "true" && text == "t\n");
                let end = if goes_on { 0 } else { code };
                assert_eq!(out.status.code(), Some(end), "{case}: {words}");
                assert_eq!(file(root, "d").as_deref(), Some(text), "{case}");
                if !goes_on {
                    assert!(words.contains("would be removed by"), "{case}: {words}");
                    assert_eq!(ok(root, &["rev-parse", "HEAD"]), before, "{case}");
                }
            }
        }
    }
}

#[test]
fn a_file_that_a_sparse_checkout_leaves_out() {
    for program in programs() {
        for (args, _) in TO_SIDE {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            ok(root, &["init", "-q", "-b", "main"]);
            fs::create_dir(root.join("d")).unwrap();
            fs::write(root.join("k"), "k\n").unwrap();
            fs::write(root.join("d/x"), "1\n").unwrap();
            ok(root, &["add", "d/x", "k"]);
            ok(root, &["commit", "-qm", "one"]);
            fs::write(root.join("d/x"), "2\n").unwrap();
            ok(root, &["commit", "-qam", "two"]);
            ok(root, &["branch", "side"]);
            ok(root, &["sparse-checkout", "set", "--no-cone", "/*", "!/d/"]);
            assert_eq!(file(root, "d/x"), None);
            ok(root, &["reset", "-q", "--soft", "HEAD~1"]);
            let out = run(program, root, args);
            let case = format!("{program} {args:?}");
            assert_eq!(out.status.code(), Some(0), "{case}: {}", error_of(&out));
            assert_eq!(file(root, "d/x"), None, "{case}");
            let head = ok(root, &["rev-parse", "HEAD"]);
            assert_eq!(head, ok(root, &["rev-parse", "side"]), "{case}");
        }
    }
}

/// The staged `D` is another file than the `d` of the user, where the disk tells them apart.
#[test]
fn a_staged_file_in_another_case_does_not_stand_for_an_untracked_one() {
    for program in programs() {
        for (args, code) in TO_SIDE {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            ok(root, &["init", "-q", "-b", "main"]);
            ok(root, &["config", "core.ignoreCase", "true"]);
            fs::create_dir(root.join("d")).unwrap();
            if root.join("D").exists() {
                return;
            }
            fs::write(root.join("d/x"), "x\n").unwrap();
            fs::write(root.join("k"), "k\n").unwrap();
            ok(root, &["add", "d/x", "k"]);
            ok(root, &["commit", "-qm", "one"]);
            ok(root, &["checkout", "-q", "-b", "side"]);
            ok(root, &["rm", "-q", "d/x"]);
            ok(root, &["commit", "-qm", "two"]);
            ok(root, &["checkout", "-q", "main"]);
            ok(root, &["rm", "-q", "d/x"]);
            fs::write(root.join("D"), "staged\n").unwrap();
            ok(root, &["add", "D"]);
            fs::write(root.join("d"), "mine\n").unwrap();
            let before = ok(root, &["rev-parse", "HEAD"]);
            let out = run(program, root, args);
            let words = error_of(&out);
            assert_eq!(out.status.code(), Some(code), "{program} {args:?}: {words}");
            assert!(
                words.contains("would be removed by"),
                "{program} {args:?}: {words}"
            );
            assert_eq!(
                file(root, "d").as_deref(),
                Some("mine\n"),
                "{program} {args:?}"
            );
            assert_eq!(
                ok(root, &["rev-parse", "HEAD"]),
                before,
                "{program} {args:?}"
            );
        }
    }
}
