//! `format-patch` writes the whole change of a commit: `git am` makes the same tree from the
//! message, also for file modes, symbolic links, submodules, renames, binary files, file names
//! with spaces and contents that are not UTF-8.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, cwd: &Path, args: &[&str], input: &[u8]) -> (Option<i32>, Vec<u8>) {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.code(), out.stdout)
}

fn git(cwd: &Path, args: &[&str], input: &[u8]) -> String {
    let (code, out) = run("git", cwd, args, input);
    assert_eq!(code, Some(0), "git {args:?}");
    String::from_utf8(out).unwrap().trim().to_string()
}

const LINK: u32 = 0o120000;
const SUBMODULE: u32 = 0o160000;
const FILE: u32 = 0o100644;
const PROGRAM: u32 = 0o100755;

/// Mode, name and content; for a submodule the content is its commit.
type Entry<'a> = (u32, &'a str, &'a [u8]);

/// Commit a tree of `files`.
fn commit(dir: &Path, message: &str, files: &[Entry]) -> String {
    let mut list = String::new();
    for (mode, name, content) in files {
        let id = if *mode == SUBMODULE {
            String::from_utf8(content.to_vec()).unwrap()
        } else {
            git(dir, &["hash-object", "-w", "--stdin"], content)
        };
        list.push_str(&format!("{mode:06o} {id}\t{name}\n"));
    }
    git(dir, &["read-tree", "--empty"], b"");
    git(dir, &["update-index", "--index-info"], list.as_bytes());
    git(dir, &["commit", "-q", "--allow-empty", "-m", message], b"");
    git(dir, &["rev-parse", "HEAD"], b"")
}

fn text(lines: std::ops::Range<u32>) -> Vec<u8> {
    lines.map(|n| format!("{n}\n")).collect::<String>().into()
}

/// A repository in which every commit after the first makes one kind of change.
fn repo(dir: &Path) -> Vec<String> {
    git(dir, &["init", "-q", "-b", "main"], b"");
    git(dir, &["config", "maintenance.auto", "false"], b"");
    git(dir, &["config", "core.autocrlf", "false"], b"");
    let (one, two) = ("1".repeat(40), "2".repeat(40));
    let (long, longer) = (text(1..40), text(1..42));
    let keep: Entry = (FILE, "keep", b"keep\n");
    let trees: Vec<(&str, Vec<Entry>)> = vec![
        ("first", vec![keep, (FILE, "a", &long)]),
        ("mode", vec![keep, (PROGRAM, "a", &long)]),
        ("mode and content", vec![keep, (FILE, "a", &longer)]),
        ("rename", vec![keep, (FILE, "b", &longer)]),
        ("rename and content", vec![keep, (FILE, "c", &long)]),
        ("link", vec![keep, (FILE, "c", &long), (LINK, "l", b"keep")]),
        (
            "link moves",
            vec![keep, (FILE, "c", &long), (LINK, "l", b"c")],
        ),
        (
            "file for link",
            vec![keep, (FILE, "c", &long), (FILE, "l", b"c\n")],
        ),
        ("binary", vec![keep, (FILE, "c", b"\0\x01\x02")]),
        ("binary changes", vec![keep, (FILE, "c", b"\0\x01\x03\xff")]),
        ("latin", vec![keep, (FILE, "c", b"caf\xe9\n")]),
        (
            "space",
            vec![keep, (FILE, "a b", b"x\n"), (FILE, "\u{fc}", b"y\n")],
        ),
        ("no newline", vec![keep, (FILE, "a b", b"x")]),
        ("submodule", vec![keep, (SUBMODULE, "sub", one.as_bytes())]),
        (
            "submodule moves",
            vec![keep, (SUBMODULE, "sub", two.as_bytes())],
        ),
        ("submodule goes", vec![keep]),
    ];
    trees
        .iter()
        .map(|(message, files)| commit(dir, message, files))
        .collect()
}

#[test]
fn git_am_makes_the_same_tree_from_the_message() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("repo");
    std::fs::create_dir(&dir).unwrap();
    let commits = repo(&dir);
    for pair in commits.windows(2) {
        let (before, after) = (&pair[0], &pair[1]);
        let what = git(&dir, &["log", "-1", "--format=%s", after], b"");
        let (code, mail) = run(ARKS, &dir, &["format-patch", "-1", "--stdout", after], b"");
        assert_eq!(code, Some(0), "{what}");
        let copy = tmp.path().join(after);
        git(
            &dir,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                copy.to_str().unwrap(),
                before,
            ],
            b"",
        );
        let (code, _) = run("git", &copy, &["am", "-q", "--keep-cr"], &mail);
        assert_eq!(code, Some(0), "{what}: {}", String::from_utf8_lossy(&mail));
        let tree = |rev: &str| git(&copy, &["rev-parse", &format!("{rev}^{{tree}}")], b"");
        assert_eq!(tree("HEAD"), tree(after), "{what}");
    }
}

#[test]
fn the_message_and_cherry_know_every_kind_of_change() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let commits = repo(dir);
    let mail = |subject: &str| {
        let format = format!("--grep=^{subject}$");
        let rev = git(dir, &["log", "-1", "--format=%H", &format], b"");
        let (_, out) = run(ARKS, dir, &["format-patch", "-1", "--stdout", &rev], b"");
        String::from_utf8_lossy(&out).into_owned()
    };
    let mode = mail("mode");
    assert!(mode.contains("\n a | 0\n 1 file changed, 0 insertions(+), 0 deletions(-)\n"));
    assert!(
        mode.contains("\nold mode 100644\nnew mode 100755\n"),
        "{mode}"
    );
    assert!(mail("rename").contains("\n a => b | 0\n"));
    assert!(mail("space").contains("\n+++ b/a b\t\n"));
    let moves = mail("submodule moves");
    assert!(moves.contains("\n sub | 2 +-\n"), "{moves}");
    assert!(moves.contains(&format!("\n+Subproject commit {}\n", "2".repeat(40))));

    let (first, last) = (&commits[0], commits.last().unwrap());
    let (code, out) = run(ARKS, dir, &["cherry", first, last], b"");
    let want: String = commits[1..].iter().map(|c| format!("+ {c}\n")).collect();
    assert_eq!((code, String::from_utf8(out).unwrap()), (Some(0), want));
}

/// Names that git puts in quotes, and one with a blank, which a tab ends (#1850).
#[test]
fn names_are_quoted_as_in_the_message_of_git() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    repo(dir);
    // git for Windows takes none of the first three into the index.
    let mut names = vec!["\u{e9} \u{fc}", "x y"];
    if !cfg!(windows) {
        names.splice(0..0, [r#""a\tb""#, r#""q\"r""#, r#""b\\c""#]);
    }
    let files = |content: &'static [u8]| -> Vec<Entry> {
        names.iter().map(|&name| (FILE, name, content)).collect()
    };
    commit(dir, "names", &files(b"one\n"));
    commit(dir, "names change", &files(b"two\n"));
    commit(dir, "names go", &files(b"two\n")[1..=names.len() / 2]);
    for rev in ["HEAD", "HEAD~", "HEAD~2"] {
        let [ours, theirs] = [ARKS, "git"].map(|program| {
            let (code, out) = run(program, dir, &["format-patch", "-1", "--stdout", rev], b"");
            assert_eq!(code, Some(0), "{program} {rev}");
            let out = String::from_utf8(out).unwrap();
            // The version of the program is behind this line.
            out.split_once("\n-- \n").unwrap().0.to_string()
        });
        assert_eq!(ours, theirs, "{rev}");
    }
}
