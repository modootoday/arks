//! How the lines of an attributes file are read: patterns in quotes, macros, `core.ignoreCase`
//! and lines that are not allowed. Compared with git.
//! Cite: <https://git-scm.com/docs/gitattributes>.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const PATHS: [&str; 13] = [
    "a", "A.md", "q r", "d/t", "d/q r", "D2/a", "d/s/c", "t\tb", "\u{e9}", "x\"y", "#h", "!n", "d",
];

/// Lines of an attributes file; `one` is the attribute to look for.
const LINES: &[&str] = &[
    "\"q r\" one",
    "\"\\141\" one",
    "\"d/t\" one",
    "\"/q r\" one",
    "\"t\\tb\" one",
    "\"\\303\\251\" one",
    "\u{e9} one",
    "\"x\\\"y\" one",
    "\"a\"one",
    "\"a one",
    "\"\\q\" one",
    "\"\" one",
    "\"[aq]*\" one",
    "\"#h\" one",
    "#h one",
    "\\#h one",
    "!n one",
    "\\!n one",
    "\"!n\" one",
    "\"\\\\!n\" one",
    "\"[attr]m\" one\na m",
    "[attr]m one\n[attr]n m\na n",
    "[attr]n m\n[attr]m one\na n",
    "[attr]n m\n[attr]m n one\na n",
    "[attr]m one\n[attr]n -m\na n",
    "[attr]m one\n[attr]m two\na m",
    "[attr]m one\na m\na -m",
    "[attr]m one\na m\na !m",
    "[attr]m one\na m\na m=v",
    "[attr]m one\na m -one",
    "[attr]m one\na -one m",
    "[attr]m one\na m=1",
    "[attr]binary one\na binary",
    "a binary\na -binary",
    "a binary\na diff",
    "[attr] one\nb two",
    "[attr]b@d one\na one",
    "[attr]m b@d one\na m",
    "[attr]-m one\na m",
    "a.md one",
    "A one",
    "d2/a one",
    "D/T one",
    "[A-B] one",
    "a bad@name one",
    "a one bad@name",
    "a =x one",
    "a - one",
    "a --one",
    "a -one=x",
    "a !one=x",
    "a one=",
    "a one=a=b",
    "a b/c one",
    "a \u{e9} one",
    "a _x-1.y one",
    "a one #c",
    "\ta\tone\t",
    "a one\r\nd/t one\r",
    "\u{feff}a one",
    "a\u{a0}one",
    "a\u{b}one",
    "a\u{c}one",
    "d/ one",
    "a/ one",
    "* one\nd !one",
];

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join(".git").join("no-config"))
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let out = run("git", dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "-q"]);
    for (key, value) in [
        ("user.name", "a"),
        ("user.email", "a@example.com"),
        ("maintenance.auto", "false"),
        ("core.ignoreCase", "false"),
        ("core.autocrlf", "false"),
        ("core.attributesFile", ".git/global"),
    ] {
        git(dir.path(), &["config", key, value]);
    }
    dir
}

/// The exit code and output of `check-attr -a`, and each line on standard error once: git reads
/// a file again for paths in another directory.
fn all_attributes(program: &str, dir: &Path) -> (Option<i32>, String, BTreeSet<String>) {
    let args = ["check-attr", "-a", "--"];
    let out = run(program, dir, &[&args[..], &PATHS[..]].concat());
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let said = text(&out.stderr).lines().map(str::to_string).collect();
    (out.status.code(), text(&out.stdout), said)
}

fn compare(file: &str, ignore_case: &str) {
    let dir = repository();
    let dir = dir.path();
    git(dir, &["config", "core.ignoreCase", ignore_case]);
    let file = dir.join(file);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let long = format!("{} one\na one", "x".repeat(2100));
    for lines in LINES.iter().copied().chain([long.as_str()]) {
        fs::write(&file, format!("{lines}\n")).unwrap();
        let [expected, found] = ["git", ARKS].map(|program| all_attributes(program, dir));
        let lines = &lines[..lines.len().min(60)];
        assert_eq!(found, expected, "{lines:?} in {}", file.display());
    }
}

#[test]
fn lines_at_the_top() {
    compare(".gitattributes", "false");
}

#[test]
fn lines_without_regard_to_case() {
    compare(".gitattributes", "true");
}

#[test]
fn lines_in_a_directory() {
    compare("d/.gitattributes", "false");
}

#[test]
fn lines_in_the_file_of_the_repository() {
    compare(".git/info/attributes", "false");
}

#[test]
fn lines_in_the_file_of_the_user() {
    compare(".git/global", "false");
}

fn commit_files(dir: &Path) {
    for name in ["a", "A.md", "q r", "d/t"] {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "1\n2\n").unwrap();
    }
    git(dir, &["add", "a", "A.md", "q r", "d/t"]);
    if dir.join(".gitattributes").exists() {
        git(dir, &["add", ".gitattributes"]);
    }
    git(dir, &["commit", "-qm", "one"]);
}

#[test]
fn archive_reads_the_file_of_the_user_and_the_case() {
    let dir = repository();
    let dir = dir.path();
    commit_files(dir);
    for (ignore_case, lines) in [
        ("false", "\"q r\" export-ignore\n"),
        ("false", "a.md export-ignore\n"),
        ("true", "a.md export-ignore\n"),
        ("true", "D/T export-ignore\n"),
        ("false", "[attr]m export-ignore\n[attr]n m\na n\n"),
        ("false", "[attr]m export-ignore\na m\na -m\n"),
        ("false", "a bad@name export-ignore\n"),
    ] {
        git(dir, &["config", "core.ignoreCase", ignore_case]);
        fs::write(dir.join(".git/global"), lines).unwrap();
        let [expected, found] = ["git", ARKS].map(|program| {
            let out = run(program, dir, &["archive", "--format=tar", "HEAD"]);
            (out.status.code(), out.stdout)
        });
        assert_eq!(expected.0, Some(0));
        assert!(found == expected, "{lines:?} core.ignoreCase={ignore_case}");
    }
}

#[test]
fn clone_writes_files_by_the_same_lines() {
    for lines in [
        "\"q r\" text eol=crlf\n",
        "[attr]m text eol=crlf\n[attr]n m\na n\n",
        "[attr]m text eol=crlf\na m\na -m\n",
        "a bad@name text eol=crlf\n",
    ] {
        let dir = repository();
        let dir = dir.path();
        fs::write(dir.join(".gitattributes"), lines).unwrap();
        commit_files(dir);
        let [expected, found] = [("git", "x"), (ARKS, "y")].map(|(program, to)| {
            let to = format!(".git/{to}");
            let out = run(program, dir, &["clone", "-q", ".", &to]);
            assert!(out.status.success(), "{program}: {out:?}");
            ["a", "A.md", "q r", "d/t"].map(|name| fs::read(dir.join(&to).join(name)).unwrap())
        });
        assert_eq!(found, expected, "{lines:?}");
    }
}
