//! Where `apply` and `am` put a hunk, compared with git.
//! Cite: <https://git-scm.com/docs/git-apply> (`--unidiff-zero`, `--reject`, `-C`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const HEADER: &str = "diff --git a/f b/f\n--- a/f\n+++ b/f\n";

/// The exit code and the output of `program`, without the configuration of the machine.
fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

/// A repository `r` with the empty file `f` in a directory.
fn repository() -> (TempDir, PathBuf) {
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    fs::write(dir.join("f"), "").unwrap();
    git(&dir, &["add", "f"]);
    git(&dir, &["commit", "-qm", "empty"]);
    (outer, dir)
}

/// The exit code, `f` in the work tree and in the index after `args`.
fn applied(program: &str, dir: &Path, old: &str, args: &[&str]) -> (Option<i32>, String, String) {
    let _ = fs::remove_dir_all(dir.join(".git/rebase-apply"));
    git(dir, &["reset", "-q", "--hard"]);
    fs::write(dir.join("f"), old).unwrap();
    git(dir, &["add", "f"]);
    if args[0] == "am" {
        git(dir, &["commit", "-q", "--allow-empty", "-m", "old"]);
    }
    let (code, _) = run(program, dir, args);
    let text = fs::read_to_string(dir.join("f")).unwrap();
    (code, text, git(dir, &["cat-file", "-p", ":f"]))
}

/// `hunks` applied to `old` with `options`; what git makes of it.
fn check(place: &(TempDir, PathBuf), old: &str, hunks: &str, options: &[&str]) -> String {
    let (outer, dir) = place;
    fs::write(outer.path().join("p"), format!("{HEADER}{hunks}")).unwrap();
    let args = [&["apply"][..], options, &["../p"]].concat();
    let as_git = applied("git", dir, old, &args);
    let result = applied(ARKS, dir, old, &args);
    assert_eq!(result, as_git, "{options:?} {old:?}\n{hunks}");
    as_git.1
}

/// `hunks` in a mail, applied to `old`.
fn check_mail(place: &(TempDir, PathBuf), old: &str, hunks: &str) {
    let (outer, dir) = place;
    let mail = format!(
        "From 1234567890123456789012345678901234567890 Mon Sep 17 00:00:00 2001\n\
         From: A <a@example.com>\nDate: Thu, 1 Jan 2026 10:00:00 +0000\nSubject: s\n\n\
         ---\n{HEADER}{hunks}-- \n2.43.0\n"
    );
    fs::write(outer.path().join("m"), mail).unwrap();
    let args = ["am", "-q", "../m"];
    let as_git = applied("git", dir, old, &args);
    assert_eq!(
        applied(ARKS, dir, old, &args),
        as_git,
        "am {old:?}\n{hunks}"
    );
}

const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";

#[test]
fn a_line_number_after_the_end_is_the_end() {
    let place = repository();
    for old in ["", "1\n", "1\n2\n1\n2\n", "1"] {
        for line in [0, 1, 2, 3, 5, 40] {
            for hunk in [
                format!("@@ -{line},0 +{} @@\n+x\n", line + 1),
                format!("@@ -{line} +{line},2 @@\n 2\n+x\n"),
                format!("@@ -{line} +{line},2 @@\n+x\n 1\n"),
                format!("@@ -{line} +{line} @@\n-1\n+x\n"),
                format!("@@ -{line},2 +{line},2 @@\n-1\n+x\n 2\n"),
                format!("@@ -{line} +{},0 @@\n-1\n", line.max(1) - 1),
            ] {
                for options in [&[][..], &["-R"], &["--unidiff-zero"]] {
                    check(&place, old, &hunk, options);
                }
                check_mail(&place, old, &hunk);
            }
        }
    }
    let appended = check(&place, "1\n", "@@ -5,0 +6 @@\n+x\n", &["--index"]);
    assert_eq!(appended, "1\nx\n");
}

#[test]
fn a_patch_without_context_is_applied_with_unidiff_zero() {
    let place = repository();
    let dir = &place.1;
    for new in [
        "1\n2\n3\nx\n4\n5\n6\n7\n8\n9\n",
        "x\n1\n2\n3\n4\n5\n6\n7\n8\n9\n",
        "1\n2\n3\nx\n5\n6\n7\n8\n9\n",
        "1\n2\n3\n5\n6\n7\n8\n9\n",
        "2\n3\n4\n5\nx\ny\n6\n8\n9\n",
        "1\n2\n3\n4\n5\n6\n7\n8\n",
        "1\n1\n2\n3\n3\n4\n5\n6\nx\n8\n9\nx",
    ] {
        fs::write(dir.join("f"), LINES).unwrap();
        git(dir, &["add", "f"]);
        fs::write(dir.join("f"), new).unwrap();
        let patch = git(dir, &["diff", "-U0"]);
        let (_, hunks) = patch.split_once("+++ b/f\n").unwrap();
        for options in [
            &["--unidiff-zero", "--index"][..],
            &["--unidiff-zero", "--cached"],
            &["--unidiff-zero", "--reject"],
            &["--reject"],
            &[],
        ] {
            check(&place, LINES, hunks, options);
        }
        assert_eq!(check(&place, LINES, hunks, &["--unidiff-zero"]), new);
        let back = check(&place, new, hunks, &["--unidiff-zero", "-R"]);
        assert_eq!(back, LINES);
        let _ = fs::remove_file(dir.join("f.rej"));
        // `am` has no such option.
        check_mail(&place, LINES, hunks);
    }
}

#[test]
fn the_search_begins_at_the_line_in_the_new_file() {
    let place = repository();
    let old = "a\n1\nb\na\n1\nb\na\n1\nb\na\n1\nb\n";
    let hunk = |from: usize, to: usize| format!("@@ -{from},3 +{to},3 @@\n a\n-1\n+x\n b\n");
    let last = "@@ -7,2 +7,2 @@\n x\n-b\n+c\n@@ -4,3 +4,3 @@\n a\n-1\n+y\n b\n";
    for from in [0, 1, 2, 6, 10, 20] {
        for to in [1, 3, 5, 6, 7, 9, 20] {
            check(&place, old, &hunk(from, to), &[]);
            check(&place, old, &hunk(from, to), &["-R"]);
            check_mail(&place, old, &hunk(from, to));
            // Lines of one hunk are not taken again by the next.
            let two = hunk(from, to) + &hunk(7, 7);
            check(&place, old, &two, &[]);
            check(&place, old, &(hunk(from, to) + last), &["--reject"]);
        }
    }
    let _ = fs::remove_file(place.1.join("f.rej"));
    let first = check(&place, old, &hunk(10, 1), &[]);
    assert_eq!(first, "a\nx\nb\na\n1\nb\na\n1\nb\na\n1\nb\n");
}

#[test]
fn a_last_line_without_a_line_end_fits_one_with_it() {
    let place = repository();
    let none = "\\ No newline at end of file\n";
    let hunks = [
        format!("@@ -1,3 +1,3 @@\n 1\n-x\n+y\n 2\n{none}"),
        format!("@@ -1,2 +1,2 @@\n 1\n-x\n{none}+y\n"),
        format!("@@ -1,2 +1,2 @@\n 1\n-x\n{none}+y\n{none}"),
        format!("@@ -1,2 +1,2 @@\n 1\n-x\n+y\n{none}"),
        format!("@@ -2 +2,2 @@\n x\n{none}+z\n"),
        format!("@@ -2,2 +2 @@\n-x\n 2\n{none}"),
    ];
    for old in [
        "1\nx\n2\n3\n",
        "1\nx\n2\n",
        "1\nx\n2",
        "1\nx\n",
        "1\nx",
        "1\nxx\n2z\n",
    ] {
        for hunk in &hunks {
            for options in [&[][..], &["--unidiff-zero"], &["-R"]] {
                check(&place, old, hunk, options);
            }
            check_mail(&place, old, hunk);
        }
    }
    let joined = check(&place, "1\nx\n2\n3\n", &hunks[0], &[]);
    assert_eq!(joined, "1\ny\n23\n");
}

/// The exit code of `args`, `n` after it, and whether there is `f` and `f.rej`.
fn seen(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, Option<String>, bool, bool) {
    git(dir, &["reset", "-q", "--hard"]);
    git(dir, &["clean", "-fdq"]);
    let (code, _) = run(program, dir, args);
    let n = fs::read_to_string(dir.join("n")).ok();
    let is_there = |name: &str| dir.join(name).exists();
    (code, n, is_there("f"), is_there("f.rej"))
}

#[test]
fn a_removal_that_does_not_fit_leaves_no_rejects() {
    let (outer, dir) = repository();
    fs::write(dir.join("f"), "1\n2\n").unwrap();
    git(&dir, &["commit", "-qam", "lines"]);
    for header in ["diff --git a/f b/f\ndeleted file mode 100644\n", ""] {
        for new in ["/dev/null", "b/f"] {
            for hunk in ["@@ -1 +0,0 @@\n-1\n", "@@ -1,2 +0,0 @@\n-1\n-x\n"] {
                let patch = format!("{header}--- a/f\n+++ {new}\n{hunk}");
                fs::write(outer.path().join("p"), &patch).unwrap();
                let args = ["apply", "--reject", "../p"];
                let as_git = seen("git", &dir, &args);
                assert_eq!(seen(ARKS, &dir, &args), as_git, "{patch}");
            }
        }
    }
}
