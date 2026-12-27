//! What works on a branch whose file is damaged or names a missing commit: git-checkout(1),
//! git-reset(1), git-branch(1), git-status(1). Each case has fixed values, and is compared with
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
        .env("GIT_AUTHOR_NAME", "Damage Tester")
        .env("GIT_AUTHOR_EMAIL", "damage@example.com")
        .env("GIT_COMMITTER_NAME", "Damage Tester")
        .env("GIT_COMMITTER_EMAIL", "damage@example.com")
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

const MISSING: &str = "1234567890123456789012345678901234567890\n";

/// `main` is one commit in front of `side`: it has `b`. `a` is edited and `c` is new and staged.
fn damaged(content: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a"), "one\n").unwrap();
    ok(root, &["add", "a"]);
    ok(root, &["commit", "-qm", "one"]);
    ok(root, &["branch", "side"]);
    fs::write(root.join("b"), "two\n").unwrap();
    ok(root, &["add", "b"]);
    ok(root, &["commit", "-qm", "two"]);
    fs::write(root.join("a"), "edited\n").unwrap();
    fs::write(root.join("c"), "new\n").unwrap();
    ok(root, &["add", "c"]);
    fs::write(root.join(".git/refs/heads/main"), content).unwrap();
    dir
}

fn read(root: &Path, name: &str) -> Option<String> {
    fs::read_to_string(root.join(name)).ok()
}

fn index(root: &Path) -> String {
    ok(root, &["ls-files"]).replace('\n', " ")
}

fn error_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The files and the index stay as they are: there is no commit to compare them with.
#[test]
fn a_switch_to_a_named_commit() {
    let cases: [(&[&str], &str); 6] = [
        (&["checkout", "side"], "ref: refs/heads/side\n"),
        (&["switch", "side"], "ref: refs/heads/side\n"),
        (&["checkout", "-b", "n", "side"], "ref: refs/heads/n\n"),
        (&["switch", "-c", "n", "side"], "ref: refs/heads/n\n"),
        (
            &["checkout", "--orphan", "n", "side"],
            "ref: refs/heads/n\n",
        ),
        (&["checkout", "--detach", "side"], ""),
    ];
    for program in programs() {
        for content in ["", "nonsense\n", MISSING] {
            for (args, head) in cases {
                let dir = damaged(content);
                let root = dir.path();
                let side = ok(root, &["rev-parse", "side"]) + "\n";
                let out = run(program, root, args);
                let what = format!("{program} {args:?} {content:?}");
                assert_eq!(out.status.code(), Some(0), "{what}: {}", error_of(&out));
                let listed = String::from_utf8_lossy(&out.stdout);
                assert_eq!(listed, "M\ta\nA\tb\nA\tc\n", "{what}");
                let head = if head.is_empty() { &side } else { head };
                assert_eq!(read(root, ".git/HEAD").as_deref(), Some(head), "{what}");
                assert_eq!(read(root, "a").as_deref(), Some("edited\n"), "{what}");
                assert_eq!(read(root, "b").as_deref(), Some("two\n"), "{what}");
                assert_eq!(read(root, "c").as_deref(), Some("new\n"), "{what}");
                assert_eq!(index(root), "a b c", "{what}");
                let branch = read(root, ".git/refs/heads/main");
                assert_eq!(branch.as_deref(), Some(content), "{what}");
            }
        }
    }
}

/// A file that cannot be read counts as no commit: nothing is left in the index, and `--hard`
/// removes the files that were in it.
#[test]
fn a_reset_where_the_file_cannot_be_read() {
    let not_kept = "error: You do not have a valid HEAD.\n\
                    fatal: Could not reset index file to revision 'HEAD'.\n";
    let cases: [(&[&str], i32, &str, &str); 6] = [
        (&["reset", "-q"], 0, "", "abc"),
        (&["reset", "--soft"], 0, "a b c", "abc"),
        (&["reset", "-q", "--", "a"], 0, "b c", "abc"),
        (&["reset", "--hard"], 0, "", ""),
        (&["reset", "--keep"], 128, "a b c", "abc"),
        (&["reset", "--merge"], 128, "a b c", "abc"),
    ];
    for program in programs() {
        for content in ["", "nonsense\n"] {
            for (args, code, listed, files) in cases {
                let dir = damaged(content);
                let root = dir.path();
                fs::write(root.join("untracked"), "u\n").unwrap();
                let out = run(program, root, args);
                let said = error_of(&out);
                let what = format!("{program} {args:?} {content:?}");
                assert_eq!(out.status.code(), Some(code), "{what}: {said}");
                if args.contains(&"--keep") {
                    assert_eq!(said, not_kept, "{what}");
                }
                assert_eq!(index(root), listed, "{what}");
                let there: String = ["a", "b", "c"]
                    .into_iter()
                    .filter(|name| root.join(name).exists())
                    .collect();
                assert_eq!(there, files, "{what}");
                assert!(root.join("untracked").exists(), "{what}");
                let branch = read(root, ".git/refs/heads/main");
                assert_eq!(branch.as_deref(), Some(content), "{what}");
            }
        }
    }
}

#[test]
fn what_is_refused() {
    let no_head = "fatal: failed to resolve HEAD as a valid ref\n";
    let no_object = "fatal: bad object HEAD\n";
    let cases: [(&str, &[&str], &str); 9] = [
        ("", &["branch"], no_head),
        ("", &["branch", "-m", "other"], no_head),
        ("", &["branch", "-D", "side"], no_head),
        ("", &["branch", "n", "side"], no_head),
        ("nonsense\n", &["branch", "-m", "other"], no_head),
        (MISSING, &["status"], no_object),
        (MISSING, &["status", "-s"], no_object),
        (
            MISSING,
            &["reset", "--hard"],
            "fatal: Could not parse object 'HEAD'.\n",
        ),
        (
            MISSING,
            &["commit", "--dry-run"],
            "fatal: could not parse HEAD\n",
        ),
    ];
    for program in programs() {
        for (content, args, words) in cases {
            let dir = damaged(content);
            let root = dir.path();
            let before = (read(root, ".git/HEAD"), index(root), read(root, "b"));
            let out = run(program, root, args);
            let what = format!("{program} {args:?} {content:?}");
            assert_eq!(out.status.code(), Some(128), "{what}");
            assert_eq!(error_of(&out), words, "{what}");
            let after = (read(root, ".git/HEAD"), index(root), read(root, "b"));
            assert_eq!(after, before, "{what}");
            let branch = read(root, ".git/refs/heads/main");
            assert_eq!(branch.as_deref(), Some(content), "{what}");
        }
    }
}
