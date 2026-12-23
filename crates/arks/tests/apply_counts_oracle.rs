//! `apply` and the counts in the hunk headers of a patch, compared with git.
//! Cite: <https://git-scm.com/docs/git-apply> (`--recount`, `--cached`).

use std::fs;
use std::path::Path;
use std::process::Command;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const HEAD: &str = "--- a/f\n+++ b/f\n";

/// The exit code and what `program` writes to standard error.
fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap();
    let mut text = String::from_utf8(out.stdout).unwrap();
    text.push_str(&String::from_utf8(out.stderr).unwrap());
    (out.status.code(), text)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

/// A repository `r` with the files `f` and `g`, each with the lines 1 to 3; none without git.
fn repository() -> Option<tempfile::TempDir> {
    Command::new("git").arg("--version").output().ok()?;
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    for file in ["f", "g"] {
        fs::write(dir.join(file), "1\n2\n3\n").unwrap();
    }
    git(&dir, &["add", "f", "g"]);
    Some(outer)
}

/// The number of the line that is called corrupt, as git has written it before and after 2.44.
fn corrupt_line(text: &str) -> Option<usize> {
    let (_, place) = text.split_once("corrupt patch at ")?;
    let number = place.lines().next()?.rsplit([':', ' ']).next()?;
    number.parse().ok()
}

/// What `apply` with `args` does to `patch`: exit code, corrupt line, both files, the index.
fn applied(
    program: &str,
    dir: &Path,
    patch: &str,
    args: &[&str],
) -> (Option<i32>, Option<usize>, [String; 3]) {
    git(dir, &["checkout-index", "-f", "-a"]);
    let before = git(dir, &["write-tree"]);
    fs::write(dir.join("../p"), patch).unwrap();
    let (code, text) = run(program, dir, &[&["apply"], args, &["../p"]].concat());
    let read = |file: &str| fs::read_to_string(dir.join(file)).unwrap_or_default();
    let after = [read("f"), read("g"), git(dir, &["ls-files", "-s"])];
    git(dir, &["read-tree", before.trim()]);
    (code, corrupt_line(&text), after)
}

#[test]
fn every_pair_of_counts_is_taken_as_by_git() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    let second = "@@ -3 +3 @@\n-3\n+drei\n";
    for lines in [" 1\n-2\n+two\n 3\n", " 1\n-2\n+two\n+more\n 3\n"] {
        for after in ["", second, "-- \n2.43.0\n\n", "text\n"] {
            for (old, new) in (0..25).map(|n| (n / 5, n % 5)) {
                let patch = format!("{HEAD}@@ -1,{old} +1,{new} @@\n{lines}{after}");
                for args in [&["--cached"][..], &["--recount"]] {
                    let expected = applied("git", &dir, &patch, args);
                    let found = applied(ARKS, &dir, &patch, args);
                    assert_eq!(found, expected, "{args:?}\n{patch}");
                }
            }
        }
    }
}

#[test]
fn headers_in_other_places_are_taken_as_by_git() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    let hunk = "@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n";
    let of_g = HEAD.replace("/f", "/g");
    let patches = [
        format!("text\n{hunk}{HEAD}{hunk}"),
        format!("diff --git a/f b/f\n{hunk}"),
        format!("diff --git a/f b/f\nindex 0..1 100644\n{hunk}"),
        format!("{HEAD}{}", hunk.replace(" @@\n", "\n")),
        format!("{HEAD}{}", hunk.replace("-1,3", "-1,x")),
        format!("{HEAD}{}", hunk.trim_end()),
        format!("{HEAD}{}", hunk.replace(" 1\n", "\\ x\n 1\n")),
        format!("{HEAD}{}", hunk.replace(" 1\n", "\t1\n")),
        format!("{HEAD}@@ -1,3 +1,3 @@\n 1\n 2\n 3\n"),
        format!("{HEAD}{hunk}{of_g}{}", hunk.replace(",3", ",4")),
        format!(
            "{HEAD}{}diff --git a/g b/g\n{of_g}{hunk}",
            hunk.replace(",3", ",2")
        ),
        format!("{HEAD}{hunk}text\n{hunk}"),
        format!(
            "{HEAD}{}\\ No newline at end of file\n@@ -3 +3 @@\n-3\n+x\n",
            hunk
        ),
        format!("{HEAD}{hunk}\\ short\n"),
        format!(
            "diff --git a/f b/f\n{HEAD}{hunk}{HEAD}{}",
            hunk.replace("two", "2")
                .replace("-2", "-two")
                .replace("+2", "+zwei")
        ),
        format!("{HEAD}text\n"),
        "diff --git a/f b/f\nindex 0..1 100644\n".to_owned(),
    ];
    for patch in &patches {
        for args in [&["--cached"][..], &["--recount"], &["--check"], &["-R"]] {
            let expected = applied("git", &dir, patch, args);
            let found = applied(ARKS, &dir, patch, args);
            assert_eq!(found, expected, "{args:?}\n{patch}");
        }
    }
}

#[test]
fn a_file_changed_twice_is_undone() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    let second = "@@ -1,3 +1,3 @@\n 1\n-two\n+zwei\n 3\n";
    let patch = format!("{HEAD}@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n{HEAD}{second}");
    fs::write(dir.join("../p"), patch).unwrap();
    for args in [&["apply", "../p"][..], &["apply", "-R", "../p"]] {
        assert_eq!(run(ARKS, &dir, args), (Some(0), String::new()), "{args:?}");
    }
    assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), "1\n2\n3\n");
}

#[test]
fn a_file_with_other_line_ends_is_unchanged_after_apply_cached() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    fs::write(dir.join(".gitattributes"), "f text eol=crlf\n").unwrap();
    fs::write(dir.join("f"), "1\r\ntwo\r\n3\r\n").unwrap();
    let patch = format!("{HEAD}@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n");
    fs::write(dir.join("../p"), patch).unwrap();
    let (code, text) = run(ARKS, &dir, &["apply", "--cached", "../p"]);
    assert_eq!(code, Some(0), "{text}");
    let status = git(&dir, &["status", "--porcelain", "f"]);
    assert_eq!(status, "A  f\n");
}
