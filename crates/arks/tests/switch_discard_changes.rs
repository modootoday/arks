//! `switch --discard-changes` gives up edits, not a file that git does not know.
//!
//! The values are those of git 2.43.0 and 2.56.1; each case runs with the installed git too.
//! Cite: <https://git-scm.com/docs/git-switch> (`--discard-changes`, `--overwrite-ignore`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const DISCARD: &[&str] = &["switch", "--discard-changes", "has"];

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn put(top: &Path, path: &str, text: &str) {
    let file = top.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// `main` has `a`, `old` and `d/k`. `has` has another `a`, no `old`, and also `notes`, `d/notes`
/// and `p/q`.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    for path in ["a", "old", "d/k"] {
        put(top, path, "main\n");
    }
    git(top, &["add", "a", "old", "d"]);
    git(top, &["commit", "-qm", "main"]);
    git(top, &["switch", "-qc", "has"]);
    for path in ["a", "notes", "d/notes", "p/q"] {
        put(top, path, "theirs\n");
    }
    git(top, &["rm", "-q", "old"]);
    git(top, &["add", "a", "notes", "d", "p"]);
    git(top, &["commit", "-qm", "has"]);
    git(top, &["switch", "-q", "main"]);
    dir
}

fn stays(prepare: impl Fn(&Path), args: &[&str], message: &str, path: &str) {
    refused(prepare, args, &format!("error: {message}"), path);
}

/// Runs `args` with both programs after `prepare`: they end with 128 and `message`, on the same
/// branch, with the same index and with the text `mine` in the file `path`.
fn refused(prepare: impl Fn(&Path), args: &[&str], message: &str, path: &str) {
    for program in ["git", ARKS] {
        let dir = repository();
        let top = dir.path();
        prepare(top);
        let staged = git(top, &["ls-files", "-s"]);
        let out = run(program, top, args);
        let told = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(128), "{program} {args:?}: {told}");
        assert_eq!(told.trim_end(), message, "{program} {args:?}");
        let text = fs::read_to_string(top.join(path)).unwrap();
        assert_eq!(text, "mine\n", "{program} {args:?}");
        let head = git(top, &["symbolic-ref", "HEAD"]);
        assert_eq!(head, "refs/heads/main\n", "{program} {args:?}");
        assert_eq!(git(top, &["ls-files", "-s"]), staged, "{program} {args:?}");
        assert_eq!(git(top, &["branch", "--list", "new"]), "", "{program}");
    }
}

/// Runs `args` with both programs after `prepare`: they end with 0 and `path` has `text`.
fn goes(prepare: impl Fn(&Path), args: &[&str], path: &str, text: &str) {
    for program in ["git", ARKS] {
        let dir = repository();
        prepare(dir.path());
        let out = run(program, dir.path(), args);
        assert_eq!(out.status.code(), Some(0), "{program} {args:?}: {out:?}");
        let found = fs::read_to_string(dir.path().join(path)).unwrap();
        assert_eq!(found, text, "{program} {args:?}");
    }
}

fn overwritten(path: &str) -> String {
    format!("Untracked working tree file '{path}' would be overwritten by merge.")
}

fn ignore(top: &Path, rule: &str) {
    fs::create_dir_all(top.join(".git/info")).unwrap();
    fs::write(top.join(".git/info/exclude"), format!("{rule}\n")).unwrap();
}

#[test]
fn an_untracked_file_stays() {
    for path in ["notes", "d/notes", "p/q", "p"] {
        stays(
            |top| put(top, path, "mine\n"),
            DISCARD,
            &overwritten(path),
            path,
        );
    }
}

#[test]
fn an_untracked_file_stays_with_every_form_of_the_command() {
    for args in [
        &["switch", "--discard-changes", "-c", "new", "has"][..],
        &["switch", "--discard-changes", "-C", "new", "has"],
        &["switch", "--discard-changes", "--detach", "has"],
        &["switch", "--discard-changes", "--no-force", "has"],
        &[
            "switch",
            "--discard-changes",
            "--no-overwrite-ignore",
            "has",
        ],
    ] {
        let prepare = |top: &Path| put(top, "notes", "mine\n");
        stays(prepare, args, &overwritten("notes"), "notes");
    }
}

/// The branch is made from the one of a remote, whose name is not given.
#[test]
fn an_untracked_file_stays_when_the_branch_is_of_a_remote() {
    let prepare = |top: &Path| {
        git(top, &["config", "remote.o.url", "nowhere"]);
        let fetch = "+refs/heads/*:refs/remotes/o/*";
        git(top, &["config", "remote.o.fetch", fetch]);
        git(top, &["update-ref", "refs/remotes/o/has", "has"]);
        git(top, &["branch", "-qD", "has"]);
        put(top, "notes", "mine\n");
    };
    stays(prepare, DISCARD, &overwritten("notes"), "notes");
}

#[test]
fn a_file_taken_out_of_the_index_stays() {
    let prepare = |top: &Path| {
        git(top, &["rm", "-q", "--cached", "a"]);
        put(top, "a", "mine\n");
    };
    stays(prepare, DISCARD, &overwritten("a"), "a");
    let same = &["switch", "--discard-changes", "main"];
    stays(prepare, same, &overwritten("a"), "a");
}

/// The directory is in the place of a new file, or of a tracked one that the branch does not have.
#[test]
fn an_untracked_file_in_a_directory_in_the_way_stays() {
    for dir in ["notes", "d/notes", "old"] {
        let file = format!("{dir}/mine");
        let prepare = |top: &Path| {
            let _ = fs::remove_file(top.join(dir));
            put(top, &file, "mine\n");
        };
        let message = format!("Updating '{dir}' would lose untracked files in it");
        stays(prepare, DISCARD, &message, &file);
    }
}

#[test]
fn an_ignored_file_stays_only_when_asked() {
    for path in ["notes", "d/notes"] {
        let prepare = |top: &Path| {
            ignore(top, "notes");
            put(top, path, "mine\n");
        };
        goes(prepare, DISCARD, path, "theirs\n");
        let keep = &[
            "switch",
            "--discard-changes",
            "--no-overwrite-ignore",
            "has",
        ];
        stays(prepare, keep, &overwritten(path), path);
    }
}

#[test]
fn edits_and_staged_files_are_given_up() {
    goes(|top| put(top, "a", "mine\n"), DISCARD, "a", "theirs\n");
    let staged = |top: &Path| {
        put(top, "notes", "mine\n");
        git(top, &["add", "notes"]);
        put(top, "notes", "mine again\n");
    };
    goes(staged, DISCARD, "notes", "theirs\n");
    goes(
        |top| put(top, "other", "mine\n"),
        DISCARD,
        "other",
        "mine\n",
    );
}

/// `-f` gives up an untracked file as well. Without an option `switch` refuses with 1.
#[test]
fn the_other_forms_are_as_before() {
    let prepare = |top: &Path| put(top, "notes", "mine\n");
    for args in [
        &["switch", "-f", "has"][..],
        &["switch", "-f", "--discard-changes", "has"],
        &["checkout", "-f", "has"],
    ] {
        goes(prepare, args, "notes", "theirs\n");
    }
    for program in ["git", ARKS] {
        let dir = repository();
        prepare(dir.path());
        let out = run(program, dir.path(), &["switch", "has"]);
        assert_eq!(out.status.code(), Some(1), "{program}: {out:?}");
        let text = fs::read_to_string(dir.path().join("notes")).unwrap();
        assert_eq!(text, "mine\n", "{program}");
    }
}

/// To give the edits up and to merge them exclude each other.
#[test]
fn a_merge_of_the_edits_is_refused() {
    let discard = "'--discard-changes' cannot be used with '--merge'";
    let force = "'-f' cannot be used with '-m'";
    for (args, message) in [
        (&["switch", "--discard-changes", "-m", "has"][..], discard),
        (&["switch", "--discard-changes", "-m", "main"], discard),
        (
            &["switch", "--discard-changes", "--conflict=diff3", "has"],
            discard,
        ),
        (
            &["switch", "--discard-changes", "-m", "-c", "new", "has"],
            discard,
        ),
        (&["switch", "-f", "-m", "has"], force),
        (&["switch", "-f", "-m", "--detach", "has"], force),
        (&["checkout", "-f", "-m"], force),
        (&["checkout", "-f", "-m", "has"], force),
        (&["checkout", "-f", "--conflict=merge", "has"], force),
        (&["checkout", "-f", "-m", "-b", "new", "has"], force),
        (&["checkout", "-f", "-m", "--orphan", "new", "has"], force),
        (
            &["switch", "-f", "-m", "nosuch"],
            "invalid reference: nosuch",
        ),
    ] {
        refused(
            |top| put(top, "a", "mine\n"),
            args,
            &format!("fatal: {message}"),
            "a",
        );
    }
    let last = &["switch", "-m", "--no-merge", "--discard-changes", "has"];
    goes(|top| put(top, "a", "mine\n"), last, "a", "theirs\n");
}
