//! `checkout` and `switch` in a work tree without an index file, and with an index that has
//! no entries: git-checkout(1), git-switch(1). Each case has fixed values, and is compared
//! with stock git where that is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(root)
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

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("{text}\n")).unwrap();
}

/// The programs that a case runs with: arks, and git where it is installed.
fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    let mut programs = vec![ARKS];
    programs.extend(git.is_ok_and(|out| out.status.success()).then_some("git"));
    programs
}

/// How the work tree got where it has no index entries.
#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    /// `clone --no-checkout`: no index file and no files.
    NoCheckout,
    /// The index file is gone, the files are there.
    Lost,
    /// `rm -r --cached .`: an index without entries, the files are there.
    Removed,
}

use State::{Lost, NoCheckout, Removed};

/// A clone in the directory `c`. `main` has `f` (2), `d/g` and `ign`; in `side`, which is there
/// as a branch too, `f` is 1, and `less` has `ign` only.
fn repository(state: State) -> TempDir {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    ok(&source, &["init", "-q", "-b", "main", "."]);
    write(&source, "f", "1");
    write(&source, "d/g", "g");
    write(&source, "ign", "i");
    ok(&source, &["add", "f", "d/g", "ign"]);
    ok(&source, &["commit", "-q", "-m", "one"]);
    ok(&source, &["branch", "side"]);
    write(&source, "f", "2");
    ok(&source, &["commit", "-q", "-a", "-m", "two"]);
    ok(&source, &["checkout", "-q", "-b", "less"]);
    ok(&source, &["rm", "-q", "f", "d/g"]);
    ok(&source, &["commit", "-q", "-m", "less"]);
    ok(&source, &["checkout", "-q", "main"]);
    if state == NoCheckout {
        ok(dir.path(), &["clone", "-q", "--no-checkout", "source", "c"]);
    } else {
        ok(dir.path(), &["clone", "-q", "source", "c"]);
    }
    let clone = dir.path().join("c");
    ok(&clone, &["branch", "side", "origin/side"]);
    ok(&clone, &["branch", "less", "origin/less"]);
    match state {
        NoCheckout => {}
        Lost => fs::remove_file(clone.join(".git/index")).unwrap(),
        Removed => drop(ok(&clone, &["rm", "-r", "-q", "--cached", "."])),
    }
    dir
}

/// The files below `dir` with their content, by name.
fn files(root: &Path, dir: &str, out: &mut Vec<String>) {
    let mut entries: Vec<_> = fs::read_dir(root.join(dir))
        .unwrap()
        .map(|entry| entry.unwrap())
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = format!("{dir}{}", entry.file_name().to_string_lossy());
        if entry.path().is_dir() {
            if name != ".git" {
                files(root, &format!("{name}/"), out);
            }
        } else {
            let text = fs::read_to_string(entry.path()).unwrap();
            out.push(format!("{name}={}", text.trim_end()));
        }
    }
}

/// The exit status, the files, and `HEAD` with the state of the index after `args`.
fn after(program: &str, root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = run(program, root, args);
    let mut found = Vec::new();
    files(root, "", &mut found);
    let head = ok(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let status = ok(root, &["status", "--porcelain", "-uno"]).replace('\n', ",");
    (
        out.status.code().unwrap(),
        found.join(" "),
        format!("{head} {status}").trim_end().to_string(),
    )
}

/// Run `args` in `state`, after `prepare`, with every program.
fn case(state: State, prepare: &dyn Fn(&Path), args: &[&str], want: (i32, &str, &str)) {
    for program in programs() {
        let dir = repository(state);
        let root = dir.path().join("c");
        prepare(&root);
        let (code, files, at) = after(program, &root, args);
        let what = format!("{program} {state:?} {args:?}");
        assert_eq!((code, files.as_str(), at.as_str()), want, "{what}");
    }
}

const MAIN: &str = "d/g=g f=2 ign=i";
const SIDE: &str = "d/g=g f=1 ign=i";
const NOTHING: &str = "D  d/g,D  f,D  ign";

/// `checkout` writes the files when there is no index, also without a branch name.
#[test]
fn all_files_are_written_when_there_is_no_index() {
    let none = |_: &Path| {};
    for args in [
        &["checkout"][..],
        &["checkout", "HEAD"],
        &["checkout", "-q"],
        &["checkout", "main"],
        &["checkout", "-f"],
        &["switch", "main"],
    ] {
        case(NoCheckout, &none, args, (0, MAIN, "main"));
    }
    for args in [
        &["checkout", "side"][..],
        &["switch", "side"],
        &["checkout", "-B", "side", "origin/side"],
    ] {
        case(NoCheckout, &none, args, (0, SIDE, "side"));
    }
    case(
        NoCheckout,
        &none,
        &["checkout", "--detach"],
        (0, MAIN, "HEAD"),
    );
    case(
        NoCheckout,
        &none,
        &["checkout", "-B", "new"],
        (0, MAIN, "new"),
    );
    // Only `-b` and `-c` without a start leave everything as it is.
    let at = format!("new {NOTHING}");
    case(NoCheckout, &none, &["checkout", "-b", "new"], (0, "", &at));
    case(NoCheckout, &none, &["switch", "-c", "new"], (0, "", &at));
}

/// The commit after such a `checkout` has all files.
#[test]
fn the_next_commit_keeps_the_files() {
    for program in programs() {
        let dir = repository(NoCheckout);
        let root = dir.path().join("c");
        assert!(run(program, &root, &["checkout"]).status.success());
        write(&root, "new", "n");
        ok(&root, &["add", "new"]);
        ok(&root, &["commit", "-q", "-m", "three"]);
        let names = ok(&root, &["ls-tree", "-r", "--name-only", "HEAD"]);
        assert_eq!(names, "d/g\nf\nign\nnew", "{program}");
    }
}

/// A file that is not in the index stays, whatever branch is named.
#[test]
fn files_stay_when_the_index_has_no_entries() {
    let at = format!("main {NOTHING}");
    let edited = |root: &Path| write(root, "f", "mine");
    for args in [
        &["checkout"][..],
        &["checkout", "HEAD"],
        &["checkout", "main"],
        &["switch", "main"],
        &["checkout", "side"],
        &["switch", "side"],
        &["checkout", "-B", "side", "origin/side"],
        &["checkout", "--detach"],
    ] {
        case(Lost, &edited, args, (1, "d/g=g f=mine ign=i", &at));
        case(NoCheckout, &edited, args, (1, "f=mine", &at));
    }
    case(Lost, &edited, &["checkout", "-f"], (0, MAIN, "main"));
}

/// After `rm -r --cached .` each file is a staged deletion, and that is carried over.
#[test]
fn a_switch_after_rm_cached_keeps_the_files() {
    let edited = |root: &Path| write(root, "f", "mine");
    let files = "d/g=g f=mine ign=i";
    let at = format!("main {NOTHING}");
    for args in [
        &["checkout"][..],
        &["checkout", "HEAD"],
        &["checkout", "main"],
        &["switch", "main"],
    ] {
        case(Removed, &edited, args, (0, files, &at));
    }
    // The branches differ in `f`, which is gone from the index.
    for args in [&["checkout", "side"][..], &["switch", "side"]] {
        case(Removed, &edited, args, (1, files, &at));
    }
    let side = |root: &Path| {
        edited(root);
        ok(root, &["branch", "same"]);
    };
    let at = format!("same {NOTHING}");
    case(Removed, &side, &["checkout", "same"], (0, files, &at));
    case(Removed, &side, &["switch", "same"], (0, files, &at));
}

/// A directory with a file in it stays in the place of a file, and a file in the place of a
/// directory. An ignored file and an empty directory give way.
#[test]
fn what_is_in_the_way_without_an_index() {
    let at = format!("main {NOTHING}");
    for args in [
        &["checkout"][..],
        &["checkout", "main"],
        &["switch", "main"],
    ] {
        let dir = |root: &Path| write(root, "f/x", "mine");
        case(NoCheckout, &dir, args, (1, "f/x=mine", &at));
        let file = |root: &Path| write(root, "d", "mine");
        case(NoCheckout, &file, args, (1, "d=mine", &at));
        let empty = |root: &Path| fs::create_dir(root.join("f")).unwrap();
        case(NoCheckout, &empty, args, (0, MAIN, "main"));
        let ignored = |root: &Path| {
            write(root, ".git/info/exclude", "ign");
            write(root, "ign", "mine");
        };
        case(NoCheckout, &ignored, args, (0, MAIN, "main"));
        let other = |root: &Path| write(root, "z", "mine");
        let files = format!("{MAIN} z=mine");
        case(NoCheckout, &other, args, (0, &files, "main"));
    }
}

/// arks refuses to put a directory in the place of an ignored file, where git goes on. That
/// comes before anything is made: no file, no directory and no index.
#[test]
fn an_ignored_file_in_the_place_of_a_directory_is_refused_first() {
    let dir = repository(Lost);
    let root = dir.path().join("c");
    ok(&root, &["checkout", "-q", "-f"]);
    write(&root, "a/b", "a");
    ok(&root, &["add", "a/b"]);
    ok(&root, &["commit", "-q", "-m", "three"]);
    fs::remove_file(root.join(".git/index")).unwrap();
    for name in ["a", "d"] {
        fs::remove_dir_all(root.join(name)).unwrap();
    }
    write(&root, ".git/info/exclude", "d");
    write(&root, "d", "mine");
    for args in [
        &["checkout"][..],
        &["checkout", "main"],
        &["switch", "main"],
    ] {
        assert_eq!(run(ARKS, &root, args).status.code(), Some(1), "{args:?}");
        let mut found = Vec::new();
        files(&root, "", &mut found);
        assert_eq!(found, ["d=mine", "f=2", "ign=i"], "{args:?}");
        assert!(!root.join("a").exists(), "{args:?}");
        assert!(!root.join(".git/index").exists(), "{args:?}");
    }
}

/// `worktree add --no-checkout` makes a work tree without an index as well.
#[test]
fn a_linked_work_tree_without_an_index() {
    for program in programs() {
        for (args, mine, want) in [
            (&["checkout"][..], false, (0, MAIN, "w")),
            (&["checkout", "side"], false, (0, SIDE, "side")),
            (&["checkout"], true, (1, "f=mine", "w")),
            (&["checkout", "side"], true, (1, "f=mine", "w")),
        ] {
            let dir = repository(Removed);
            let add = ["worktree", "add", "-q", "--no-checkout", "-b", "w", "../w"];
            ok(&dir.path().join("c"), &add);
            let root = dir.path().join("w");
            if mine {
                write(&root, "f", "mine");
            }
            let out = run(program, &root, args);
            let mut found = Vec::new();
            files(&root, "", &mut found);
            found.retain(|file| !file.starts_with(".git="));
            let head = ok(&root, &["rev-parse", "--abbrev-ref", "HEAD"]);
            let got = (out.status.code().unwrap(), found.join(" "), head);
            let got = (got.0, got.1.as_str(), got.2.as_str());
            assert_eq!(got, want, "{program} {args:?}");
        }
    }
}

/// A file of the commit that is left stays in the way when the other commit has none there.
#[test]
fn a_file_of_the_commit_that_is_left_is_in_the_way() {
    let at = format!("main {NOTHING}");
    for args in [
        &["checkout", "less"][..],
        &["switch", "less"],
        &["checkout", "--detach", "less"],
        &["checkout", "-B", "less", "origin/less"],
    ] {
        for (path, left) in [
            ("f", "f=mine"),
            ("f/x", "f/x=mine"),
            ("d/g", "d/g=mine"),
            ("d", "d=mine"),
        ] {
            let there = |root: &Path| write(root, path, "mine");
            case(NoCheckout, &there, args, (1, left, &at));
        }
    }
    let ignored = |root: &Path| {
        write(root, ".git/info/exclude", "f");
        write(root, "f", "mine");
    };
    let less = &["checkout", "less"];
    case(NoCheckout, &ignored, less, (0, "f=mine ign=i", "less"));
    let other = |root: &Path| write(root, "d/x", "mine");
    case(NoCheckout, &other, less, (0, "d/x=mine ign=i", "less"));
    let none = |_: &Path| {};
    case(NoCheckout, &none, less, (0, "ign=i", "less"));
}
