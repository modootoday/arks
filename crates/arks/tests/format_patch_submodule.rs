//! `format-patch` for commits that change a submodule, compared with git: the messages are the
//! same, and `git am` makes the same tree from them.
//! Cite: <https://git-scm.com/docs/git-format-patch>, <https://git-scm.com/docs/diff-format>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The exit code and the standard output of `program`.
fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8(out.stdout).unwrap())
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text.trim_end().to_owned()
}

/// The path of a submodule, and the digit that the commit it names consists of.
type Submodule = (&'static str, char);

/// The message of each commit, the file `f` and the submodules.
const SERIES: [(&str, &str, &[Submodule]); 7] = [
    ("start", "1\n", &[("m", '1')]),
    ("a line", "2\n", &[("m", '1')]),
    ("changed", "2\n", &[("m", '2')]),
    ("changed with a line", "3\n", &[("m", '3')]),
    ("added", "3\n", &[("d/n", '4'), ("m", '3')]),
    ("removed", "3\n", &[("d/n", '4')]),
    ("the last line", "4\n", &[("d/n", '4')]),
];

/// A repository with the commits of [`SERIES`]; none without git.
fn repository() -> Option<(tempfile::TempDir, PathBuf)> {
    Command::new("git").arg("--version").output().ok()?;
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "maintenance.auto", "false"]);
    git(&dir, &["config", "core.autocrlf", "false"]);
    for (message, line, submodules) in SERIES {
        fs::write(dir.join("f"), line).unwrap();
        git(&dir, &["read-tree", "--empty"]);
        git(&dir, &["add", "f"]);
        for (name, digit) in submodules {
            let commit = digit.to_string().repeat(40);
            let entry = format!("160000,{commit},{name}");
            git(&dir, &["update-index", "--add", "--cacheinfo", &entry]);
        }
        git(&dir, &["commit", "-q", "-m", message]);
    }
    Some((outer, dir))
}

/// The options of every comparison: without them the last line is the version of git.
const PLAIN: [&str; 2] = ["format-patch", "--signature=x"];

#[test]
fn patches_are_those_of_git() {
    let Some((_outer, dir)) = repository() else {
        return;
    };
    let options: [&[&str]; 5] = [
        &["--no-stat"],
        &["--no-stat", "-M", "--binary", "--full-index"],
        &["--no-stat", "--full-index"],
        &["--no-stat", "--find-renames=60%"],
        &["--no-stat", "--no-renames"],
    ];
    for options in options {
        for range in ["HEAD~6", "HEAD~5..HEAD~4", "HEAD~2..HEAD~1"] {
            let args = [&PLAIN, options, &["--stdout", range]].concat();
            let expected = run("git", &dir, &args);
            assert_eq!(expected.0, Some(0), "{args:?}");
            assert_eq!(run(ARKS, &dir, &args), expected, "{args:?}");
        }
    }
}

#[test]
fn a_series_is_written_whole() {
    let Some((outer, dir)) = repository() else {
        return;
    };
    let written = |program: &str, name: &str| {
        let out = outer.path().join(name);
        let to = out.to_str().unwrap();
        let args = [&PLAIN[..], &["-q", "--no-stat", "-o", to, "HEAD~6"]].concat();
        assert_eq!(run(program, &dir, &args).0, Some(0), "{program}");
        let mut files: Vec<(String, String)> = fs::read_dir(&out)
            .unwrap()
            .map(|file| {
                let file = file.unwrap();
                let name = file.file_name().into_string().unwrap();
                (name, fs::read_to_string(file.path()).unwrap())
            })
            .collect();
        files.sort();
        files
    };
    let expected = written("git", "of-git");
    assert_eq!(expected.len(), 6);
    assert_eq!(written(ARKS, "of-arks"), expected);
}

#[test]
fn git_am_makes_the_same_trees() {
    let Some((outer, dir)) = repository() else {
        return;
    };
    let trees = |dir: &Path| git(dir, &["log", "--format=%T %s"]);
    let made = trees(&dir);
    for options in [&[][..], &["-M", "--binary", "--full-index"]] {
        let mail = outer.path().join("mail");
        let args = [&["format-patch", "--stdout"], options, &["HEAD~6"]].concat();
        let (code, text) = run(ARKS, &dir, &args);
        assert_eq!(code, Some(0), "{args:?}");
        fs::write(&mail, text).unwrap();
        let copy = outer.path().join("copy");
        let to = copy.to_str().unwrap();
        git(&dir, &["worktree", "add", "-q", "--detach", to, "HEAD~6"]);
        let (code, text) = run("git", &copy, &["am", mail.to_str().unwrap()]);
        assert_eq!(code, Some(0), "{options:?}: {text}");
        assert_eq!(trees(&copy), made, "{options:?}");
        assert_eq!(git(&copy, &["status", "--porcelain"]), "", "{options:?}");
        fs::remove_dir_all(&copy).unwrap();
        git(&dir, &["worktree", "prune"]);
    }
}

/// The options that count the changed lines.
const COUNTS: [&str; 4] = ["--stat", "--numstat", "--shortstat", "--stat=60"];

#[test]
fn a_changed_submodule_counts_as_in_git() {
    let Some((_outer, dir)) = repository() else {
        return;
    };
    let commands: [&[&str]; 9] = [
        &["diff", "HEAD~6", "HEAD"],
        &["diff", "HEAD~5", "HEAD~4"],
        &["diff", "-M", "HEAD~3", "HEAD~2"],
        &["diff", "--cached", "HEAD~5"],
        &["diff-tree", "HEAD~3", "HEAD~1"],
        &["diff-tree", "-r", "HEAD~3", "HEAD~1"],
        &["diff-index", "--cached", "HEAD~5"],
        &["show", "HEAD~4"],
        &["log", "HEAD"],
    ];
    for command in commands {
        for count in COUNTS {
            let args = [&command[..1], &[count], &command[1..]].concat();
            let expected = run("git", &dir, &args);
            assert_eq!(expected.0, Some(0), "{args:?}");
            assert_eq!(run(ARKS, &dir, &args), expected, "{args:?}");
        }
    }
}

#[test]
fn a_message_counts_a_submodule_as_git() {
    let Some((_outer, dir)) = repository() else {
        return;
    };
    for options in [&[][..], &["--cover-letter"], &["-M", "--binary"]] {
        let args = [&PLAIN, options, &["--stdout", "HEAD~6"]].concat();
        let stat = |program: &str| -> Vec<String> {
            let (code, text) = run(program, &dir, &args);
            assert_eq!(code, Some(0), "{program} {args:?}");
            // The date of a cover letter is the present time.
            let lines = text.lines().filter(|line| !line.starts_with("Date: "));
            lines.map(str::to_owned).collect()
        };
        assert_eq!(stat(ARKS), stat("git"), "{args:?}");
    }
}
