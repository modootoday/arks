//! `diff.<driver>.textconv` in `blame`, `grep --textconv` and `cat-file --textconv`.
//!
//! Cite: <https://git-scm.com/docs/gitattributes> ("Performing text diffs of binary files"),
//! <https://git-scm.com/docs/git-blame> and <https://git-scm.com/docs/git-grep>
//! (`--textconv`), <https://git-scm.com/docs/git-cat-file> (`--textconv`, `--path`).

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const UPPER: &str = "tr a-z A-Z <";

/// Run `arks`, with `input` as its standard input.
fn run(dir: &Path, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that ends before it reads closes the pipe.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn out(dir: &Path, args: &[&str]) -> String {
    let output = run(dir, args, "");
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Two commits. `f.up` has a program that makes capital letters, `f.bad` one that fails, `plain`
/// has none. The second commit changes the second line, and one letter of the first to a capital.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    out(top, &["init", "-q", "-b", "main"]);
    out(top, &["config", "core.autocrlf", "false"]);
    out(top, &["config", "diff.upper.textconv", UPPER]);
    out(top, &["config", "diff.bad.textconv", "false"]);
    let attributes = "*.up diff=upper\n*.bad diff=bad\n";
    fs::write(top.join(".gitattributes"), attributes).unwrap();
    for (first, second) in [("one", "two"), ("One", "three")] {
        for name in ["f.up", "plain", "f.bad"] {
            fs::write(top.join(name), format!("{first}\n{second}\n")).unwrap();
        }
        out(top, &["add", "."]);
        out(top, &["commit", "-qm", second]);
    }
    dir
}

/// The text of the lines of `blame`, and for each whether the last commit is named.
fn blamed(dir: &Path, args: &[&str]) -> Vec<(bool, String)> {
    let last = out(dir, &["rev-parse", "HEAD"]);
    let last = last.trim();
    let mut lines = Vec::new();
    let mut commit = String::new();
    for line in out(dir, args).lines() {
        let word = line.split(' ').next().unwrap();
        match line.strip_prefix('\t') {
            Some(text) => lines.push((commit == last, text.to_string())),
            None if word.len() == last.len() => commit = word.to_string(),
            None => {}
        }
    }
    lines
}

fn lines(of: &[(bool, &str)]) -> Vec<(bool, String)> {
    of.iter()
        .map(|(new, text)| (*new, text.to_string()))
        .collect()
}

#[test]
fn blame_compares_and_shows_what_the_program_makes() {
    let dir = repository();
    let top = dir.path();
    let converted = lines(&[(false, "ONE"), (true, "THREE")]);
    let raw = lines(&[(true, "One"), (true, "three")]);
    for args in [
        &["blame", "--porcelain", "f.up"][..],
        &["blame", "--porcelain", "--textconv", "f.up"],
        &["blame", "--porcelain", "HEAD", "--", "f.up"],
    ] {
        assert_eq!(blamed(top, args), converted, "{args:?}");
    }
    let args = ["blame", "--porcelain", "--no-textconv", "f.up"];
    assert_eq!(blamed(top, &args), raw);
    assert_eq!(blamed(top, &["blame", "--porcelain", "plain"]), raw);

    // An edit that the program takes away is no change.
    fs::write(top.join("f.up"), "oNe\nthree\nmore\n").unwrap();
    let edited = out(top, &["blame", "-s", "f.up"]);
    let shown: Vec<&str> = edited.lines().collect();
    assert!(shown[0].ends_with(" 1) ONE") && !shown[0].starts_with("0000"));
    assert!(shown[2].ends_with(" 3) MORE") && shown[2].starts_with("0000"));

    let failed = run(top, &["blame", "f.bad"], "");
    assert_eq!(failed.status.code(), Some(128), "{failed:?}");
    assert!(failed.stdout.is_empty());
}

/// The name of the file by which the attributes choose is that of `--contents`.
#[test]
fn blame_takes_the_program_of_the_file_of_contents() {
    let dir = repository();
    let top = dir.path();
    fs::create_dir(top.join("d")).unwrap();
    for (contents, path, expected) in [
        ("f.up", "plain", "ONE"),
        ("d/../f.up", "plain", "ONE"),
        ("plain", "f.up", "One"),
    ] {
        let args = ["blame", "-s", "--contents", contents, path];
        let shown = out(top, &args);
        let first = shown.lines().next().unwrap();
        assert!(
            first.ends_with(&format!(" 1) {expected}")),
            "{args:?}: {shown}"
        );
    }
    let output = run(top, &["blame", "-s", "--contents", "-", "f.up"], "low\n");
    let shown = String::from_utf8(output.stdout).unwrap();
    assert!(shown.ends_with(" 1) low\n"), "{shown}");
}

/// Renamed without a change, a file keeps its lines: no program runs for the old name.
#[test]
fn blame_follows_an_exact_rename_with_the_lines_as_they_are() {
    let dir = repository();
    let top = dir.path();
    out(top, &["mv", "f.bad", "moved"]);
    out(top, &["commit", "-qm", "moved"]);
    let shown = out(top, &["blame", "-s", "HEAD^..HEAD", "--", "moved"]);
    assert!(shown.contains("f.bad 1) One"), "{shown}");
}

/// A symbolic link holds a name, which no program makes text of.
#[test]
fn a_symbolic_link_is_not_converted() {
    let dir = repository();
    let top = dir.path();
    let output = run(top, &["hash-object", "-w", "--stdin"], "name");
    let id = String::from_utf8(output.stdout).unwrap();
    let entry = format!("120000,{},l.up", id.trim());
    out(top, &["update-index", "--add", "--cacheinfo", &entry]);
    out(top, &["commit", "-qm", "link"]);
    let shown = out(top, &["blame", "-s", "HEAD", "--", "l.up"]);
    assert!(shown.ends_with(" 1) name\n"), "{shown}");
    for place in ["--cached", "HEAD"] {
        let output = run(top, &["grep", "--textconv", "NAME", place], "");
        assert!(output.stdout.is_empty(), "{place}: {output:?}");
    }
}

#[test]
fn grep_searches_what_the_program_makes() {
    let dir = repository();
    let top = dir.path();
    let grep = |words: &[&str]| {
        let mut args = vec!["grep"];
        args.extend(words);
        args.extend(["--", "f.up", "plain"]);
        let output = run(top, &args, "");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(grep(&["THREE"]), "");
    assert_eq!(grep(&["--no-textconv", "THREE"]), "");
    assert_eq!(grep(&["--textconv", "THREE"]), "f.up:THREE\n");
    assert_eq!(grep(&["--textconv", "three"]), "plain:three\n");
    assert_eq!(grep(&["--textconv", "--cached", "THREE"]), "f.up:THREE\n");
    assert_eq!(
        grep(&["--textconv", "-n", "TWO", "HEAD~1"]),
        "HEAD~1:f.up:2:TWO\n"
    );

    // What the program makes is text, whatever the file is.
    fs::write(top.join("f.up"), b"a\0b\nword\n").unwrap();
    assert_eq!(grep(&["word"]), "Binary file f.up matches\n");
    out(top, &["config", "diff.upper.textconv", "tr -d '\\000' <"]);
    assert_eq!(grep(&["--textconv", "word"]), "f.up:word\n");

    let args = ["grep", "--textconv", "three", "--", "f.bad"];
    assert_eq!(run(top, &args, "").status.code(), Some(128));
}

#[test]
fn cat_file_shows_what_the_program_makes() {
    let dir = repository();
    let top = dir.path();
    let shown = |args: &[&str]| {
        let mut words = vec!["cat-file"];
        words.extend(args);
        out(top, &words)
    };
    assert_eq!(shown(&["--textconv", "HEAD:f.up"]), "ONE\nTHREE\n");
    assert_eq!(shown(&["--textconv", ":f.up"]), "ONE\nTHREE\n");
    assert_eq!(shown(&["--textconv", "HEAD:plain"]), "One\nthree\n");
    assert_eq!(shown(&["-p", "HEAD:f.up"]), "One\nthree\n");
    // With `--path` that path decides, whatever the name of the object is.
    let blob = out(top, &["rev-parse", "HEAD:plain"]);
    let args = ["--textconv", "--path=x.up", blob.trim()];
    assert_eq!(shown(&args), "ONE\nTHREE\n");
    let args = ["--textconv", "--path=plain", "HEAD:f.up"];
    assert_eq!(shown(&args), "One\nthree\n");
    // A tree is shown as with `-p`.
    fs::create_dir(top.join("d")).unwrap();
    fs::write(top.join("d/g.up"), "g\n").unwrap();
    out(top, &["add", "d"]);
    out(top, &["commit", "-qm", "d"]);
    let tree = shown(&["--textconv", "HEAD:d"]);
    assert_eq!(tree, shown(&["-p", "HEAD:d"]));
    assert!(tree.starts_with("100644 blob "));

    let failed = run(top, &["cat-file", "--textconv", "HEAD:f.bad"], "");
    assert_eq!(failed.status.code(), Some(128));
    assert!(failed.stdout.is_empty());
}

#[test]
fn cat_file_takes_the_path_from_the_line_of_a_batch() {
    let dir = repository();
    let top = dir.path();
    let id = |name: &str| out(top, &["rev-parse", name]).trim().to_string();
    let (blob, tree) = (id("HEAD:f.up"), id("HEAD^{tree}"));
    let batch = |option: &str, input: &str| {
        let output = run(top, &["cat-file", option, "--textconv"], input);
        let text = String::from_utf8(output.stdout).unwrap();
        (output.status.code(), text)
    };
    let raw = format!("{blob} blob 10\nOne\nthree\n\n");
    let converted = format!("{blob} blob 10\nONE\nTHREE\n\n");
    for input in [
        "HEAD:f.up f.up\n",
        "HEAD:plain  x.up\n",
        "HEAD:f.up\tf.up\n",
    ] {
        let expected = (Some(0), converted.clone());
        assert_eq!(batch("--batch", input), expected, "{input:?}");
    }
    assert_eq!(batch("--batch", "HEAD:f.up plain\n"), (Some(0), raw));
    // A line of `--batch-command` is a name as a whole.
    let input = "contents HEAD:f.up f.up\n";
    let missing = (Some(0), "HEAD:f.up f.up missing\n".to_string());
    assert_eq!(batch("--batch-command", input), missing);
    // A blob needs its path, unless its content is not asked for.
    let header = format!("{blob} blob 10\n");
    let expected = (Some(128), header.clone());
    assert_eq!(batch("--batch", "HEAD:f.up\n"), expected);
    assert_eq!(batch("--batch-check", "HEAD:f.up\n"), (Some(0), header));
    let (code, text) = batch("--batch-check", "HEAD^{tree}\n\n");
    assert_eq!(code, Some(0));
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with(&format!("{tree} tree ")), "{text}");
    assert_eq!(lines[1], " missing");
}
