//! Mails of commits that change binary files: `git am` makes the same tree from the mail of
//! arks as from the one of git, for the content, the mode, new, deleted and renamed files, and
//! for files that only the attributes call binary.

use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, cwd: &Path, args: &[&str]) -> (Option<i32>, Vec<u8>) {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    (out.status.code(), out.stdout)
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let (code, out) = run("git", cwd, args);
    assert_eq!(code, Some(0), "git {args:?}");
    String::from_utf8(out).unwrap().trim().to_string()
}

/// A change of one commit.
enum Change<'a> {
    Write(&'a str, &'a [u8]),
    Mode(&'a str, &'a str),
    Move(&'a str, &'a str),
    Remove(&'a str),
}
use Change::{Mode, Move, Remove, Write};

/// Bytes with a NUL among the first ones. They fit no other `seed`, so that a delta would be
/// longer than the content.
fn bytes(seed: u32, len: u32) -> Vec<u8> {
    let mut state = seed;
    let next = |_| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    };
    let mut out: Vec<u8> = (0..len).map(next).collect();
    out[1] = 0;
    out
}

fn commit(dir: &Path, changes: &[Change], message: &str) {
    for change in changes {
        match change {
            Write(name, content) => {
                std::fs::write(dir.join(name), content).unwrap();
                git(dir, &["add", name]);
            }
            Mode(name, mode) => {
                git(dir, &["update-index", &format!("--chmod={mode}"), name]);
            }
            Move(from, to) => {
                git(dir, &["mv", from, to]);
            }
            Remove(name) => {
                git(dir, &["rm", "-q", name]);
            }
        }
    }
    git(dir, &["commit", "-q", "-m", message]);
}

/// The patch without its data: two programs may pack the same bytes differently, and git may
/// write a delta where arks writes the whole content.
fn without_data(mail: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(mail);
    let mut lines: Vec<String> = Vec::new();
    let mut in_data = false;
    for line in text.lines() {
        if in_data && !line.is_empty() {
            continue;
        }
        in_data = line.starts_with("literal ") || line.starts_with("delta ");
        lines.push(if in_data { "data" } else { line }.to_string());
    }
    lines
}

#[test]
fn git_am_makes_the_tree_of_the_commit() {
    let (one, two, small) = (bytes(1, 600), bytes(2, 600), bytes(3, 40));
    let text: String = (1..30).map(|n| format!("{n}\n")).collect();
    let longer = format!("{text}30\n");
    let cases: [(&str, &str, Vec<Change>); 13] = [
        ("content", "", vec![Write("f", &two)]),
        (
            "mode and content",
            "",
            vec![Write("f", &two), Mode("f", "+x")],
        ),
        ("mode", "", vec![Mode("f", "+x")]),
        ("new", "", vec![Write("n", &small)]),
        ("new program", "", vec![Write("n", &small), Mode("n", "+x")]),
        ("deleted", "", vec![Remove("f")]),
        ("emptied", "", vec![Write("f", b"")]),
        ("renamed", "", vec![Move("f", "g")]),
        (
            "renamed with a mode",
            "",
            vec![Move("f", "g"), Mode("g", "+x")],
        ),
        ("text to binary", "", vec![Write("t", &small)]),
        ("binary to text", "", vec![Write("f", b"text\n")]),
        ("-diff", "t -diff\n", vec![Write("t", longer.as_bytes())]),
        (
            "binary by name, with a mode",
            "t binary\n",
            vec![Write("t", longer.as_bytes()), Mode("t", "+x")],
        ),
    ];
    for (name, attributes, changes) in &cases {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("repo");
        std::fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "core.autocrlf", "false"]);
        git(&dir, &["config", "core.filemode", "false"]);
        let first = [
            Write("f", &one),
            Write("t", text.as_bytes()),
            Write(".gitattributes", attributes.as_bytes()),
        ];
        commit(&dir, &first, "base");
        commit(&dir, changes, name);
        for options in [&[][..], &["--full-index"], &["--no-stat"]] {
            let mut args = vec!["format-patch", "--stdout", "-1"];
            args.extend(options);
            let what = format!("{name} {options:?}");
            let (code, mail) = run(ARKS, &dir, &args);
            assert_eq!(code, Some(0), "{what}");
            let (_, of_git) = run("git", &dir, &args);
            let (got, mut want) = (without_data(&mail), without_data(&of_git));
            // The last line but one has the version of the program.
            let end = want.len().saturating_sub(2);
            want.truncate(end);
            assert_eq!(got[..got.len().min(end)], want[..], "{what}");

            let file = tmp.path().join("mail");
            std::fs::write(&file, &mail).unwrap();
            git(&dir, &["checkout", "-q", "-f", "--detach", "main~"]);
            let (code, _) = run("git", &dir, &["am", "-q", file.to_str().unwrap()]);
            assert_eq!(code, Some(0), "{what}: git am");
            let tree = |rev: &str| git(&dir, &["rev-parse", &format!("{rev}^{{tree}}")]);
            assert_eq!(tree("HEAD"), tree("main"), "{what}");
            git(&dir, &["checkout", "-q", "-f", "main"]);
        }
    }
}

/// `--no-binary` leaves the content out, as in git; the lines on the mode stay.
#[test]
fn no_binary_keeps_the_mode() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "core.filemode", "false"]);
    commit(dir, &[Write("f", &bytes(1, 600))], "base");
    commit(dir, &[Write("f", &bytes(2, 600)), Mode("f", "+x")], "both");
    let args = ["format-patch", "--stdout", "--no-binary", "-1"];
    let (code, mail) = run(ARKS, dir, &args);
    let text = String::from_utf8(mail).unwrap();
    assert_eq!(code, Some(0));
    assert!(
        text.contains("\nold mode 100644\nnew mode 100755\n"),
        "{text}"
    );
    assert!(
        text.contains("\nBinary files a/f and b/f differ\n"),
        "{text}"
    );
}
