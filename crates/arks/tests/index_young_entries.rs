//! Every command that writes the index marks the entries that are as young as
//! the index it replaces, as stock git does (#1338). Without the mark an edit
//! made in the second of its entry looks clean, and the next checkout writes
//! over it.
//!
//! The times are set, not waited for. Each case is built twice with stock git;
//! then git or arks writes the index. Skipped when `git` is not on PATH.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The second of the entries and of the index, long ago.
fn then() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn command(program: &str, dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(dir);
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_EDITOR",
        "GIT_SEQUENCE_EDITOR",
        "EDITOR",
        "VISUAL",
    ] {
        cmd.env_remove(name);
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("XDG_CONFIG_HOME", dir.join("no-such-dir"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Index Tester")
        .env("GIT_AUTHOR_EMAIL", "index@example.com")
        .env("GIT_COMMITTER_NAME", "Index Tester")
        .env("GIT_COMMITTER_EMAIL", "index@example.com");
    cmd
}

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    command(program, dir, args).output().expect("spawn")
}

fn ok(program: &str, dir: &Path, args: &[&str]) -> String {
    let out = run(program, dir, args);
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).replace('\r', "")
}

fn set_time(path: &Path) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(then())
        .unwrap();
}

/// `g` was edited in the second of its entry and of the index, `h` was not.
/// The branch `side` has another `g`; `other` waits to be added.
fn hidden_edit(autocrlf: bool) -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| ok("git", root, args);
    git(&["init", "-q", "-b", "main", "."]);
    // Else an edit in the next second shows by its change time.
    git(&["config", "core.trustctime", "false"]);
    if autocrlf {
        git(&["config", "core.autocrlf", "true"]);
    }
    let end = if autocrlf { "\r\n" } else { "\n" };
    for name in ["g", "h", "other", "third", "s"] {
        fs::write(root.join(name), format!("{name}{end}")).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);
    git(&["checkout", "-q", "-b", "side"]);
    fs::write(root.join("g"), format!("S{end}")).unwrap();
    git(&["commit", "-q", "-am", "side"]);
    git(&["checkout", "-q", "main"]);
    fs::write(root.join("s"), format!("stashed{end}")).unwrap();
    git(&["stash", "-q"]);
    fs::write(
        root.join(".git/p.diff"),
        "diff --git a/third b/third\n--- a/third\n+++ b/third\n@@ -1 +1 @@\n-third\n+patch\n",
    )
    .unwrap();
    fs::write(root.join("other"), format!("changed{end}")).unwrap();
    for name in ["g", "h"] {
        set_time(&root.join(name));
    }
    git(&["update-index", "-q", "--refresh"]);
    fs::write(root.join("g"), format!("E{end}")).unwrap();
    set_time(&root.join("g"));
    set_time(&root.join(".git/index"));
    dir
}

/// The sizes git shows for the entries of `g` and `h`.
fn sizes(root: &Path) -> Vec<String> {
    ok("git", root, &["ls-files", "--debug", "g", "h"])
        .lines()
        .filter_map(|l| l.trim().strip_prefix("size: "))
        .map(|l| l.split_whitespace().next().unwrap().to_string())
        .collect()
}

#[test]
fn every_command_that_writes_the_index_marks_a_young_edited_entry() {
    if !git_available() {
        return;
    }
    let commands: &[&[&str]] = &[
        &["add", "other"],
        &["add", "-A", "other"],
        &["rm", "-q", "--cached", "third"],
        &["mv", "third", "fourth"],
        &["reset", "-q", "--", "other"],
        &["commit", "-q", "-m", "c", "other"],
        &["commit", "-q", "--allow-empty", "-m", "c"],
        &["stash", "apply", "-q"],
        &["read-tree", "-m", "HEAD"],
        &["apply", "--index", ".git/p.diff"],
        &["apply", "--cached", ".git/p.diff"],
        &["update-index", "--chmod=+x", "third"],
        &["update-index", "--add", "other"],
        &["checkout", "-q", "--", "third"],
    ];
    let mut wrong = Vec::new();
    for args in commands {
        let mut seen = Vec::new();
        for program in ["git", ARKS] {
            let dir = hidden_edit(false);
            ok(program, dir.path(), args);
            let index = fs::metadata(dir.path().join(".git/index")).unwrap();
            // Without a new index file the old time still tells.
            let marked = index.modified().unwrap() == then() || sizes(dir.path()) == ["0", "2"];
            seen.push((
                marked,
                ok("git", dir.path(), &["diff-files", "--name-only", "g", "h"]),
                run("git", dir.path(), &["checkout", "-q", "side"])
                    .status
                    .code(),
                fs::read_to_string(dir.path().join("g")).unwrap(),
            ));
        }
        if !seen[0].0 || seen[0] != seen[1] || seen[1].3 != "E\n" {
            wrong.push(format!("{args:?}: git {:?}, arks {:?}", seen[0], seen[1]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A command that changes the index for a while puts it back with its time.
/// With a later time the edit would look clean.
#[test]
fn an_index_that_is_put_back_still_shows_the_edit() {
    if !git_available() {
        return;
    }
    let refused: &[&[&str]] = &[
        &["commit", "-q", "-e", "-m", "c", "other"],
        &["commit", "--dry-run", "-m", "c", "other"],
        &["commit", "--short", "-m", "c", "other"],
    ];
    let mut wrong = Vec::new();
    for args in refused {
        let mut seen = Vec::new();
        for program in ["git", ARKS] {
            let dir = hidden_edit(false);
            // The editor fails, so the commit fails after it staged.
            let out = command(program, dir.path(), args)
                .env("GIT_EDITOR", "false")
                .output()
                .expect("spawn");
            let status = out.status.code();
            if args.contains(&"-e") {
                assert_ne!(status, Some(0), "{program} {args:?}");
            }
            seen.push((
                status,
                ok("git", dir.path(), &["diff", "--cached", "--name-only"]),
                ok("git", dir.path(), &["diff-files", "--name-only", "g", "h"]),
            ));
        }
        if seen[0] != seen[1] || seen[1].2 != "g\n" {
            wrong.push(format!("{args:?}: git {:?}, arks {:?}", seen[0], seen[1]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The content is compared as `status` compares it, line endings included.
#[test]
fn an_unchanged_file_with_other_line_endings_keeps_its_size() {
    if !git_available() {
        return;
    }
    let mut seen = Vec::new();
    for program in ["git", ARKS] {
        let dir = hidden_edit(true);
        ok(program, dir.path(), &["add", "other"]);
        seen.push(sizes(dir.path()));
    }
    assert_eq!(seen, [["0", "3"], ["0", "3"]]);
}

/// arks does not run filter commands to compare a file (#1263). An entry it
/// cannot compare keeps its size; otherwise the file would be shown as
/// modified for good, and `commit -a` would store the content as it is in the
/// work tree.
#[cfg(unix)]
#[test]
fn a_file_under_a_filter_command_stays_unmodified() {
    if !git_available() {
        return;
    }
    let source = TempDir::new().unwrap();
    let root = source.path();
    ok("git", root, &["init", "-q", "-b", "main", "."]);
    fs::write(root.join(".gitattributes"), "*.f filter=u\n*.i ident\n").unwrap();
    // The stored content: what the clean command makes of the work tree.
    fs::write(root.join("a.f"), "ABC\n").unwrap();
    fs::write(root.join("b.i"), "$Id$\n").unwrap();
    fs::write(root.join("plain"), "p\n").unwrap();
    ok("git", root, &["add", "."]);
    ok("git", root, &["commit", "-q", "-m", "one"]);
    for program in ["git", ARKS] {
        let dir = TempDir::new().unwrap();
        let clone = dir.path().join("clone");
        ok(
            "git",
            dir.path(),
            &[
                "clone",
                "-q",
                "-c",
                "filter.u.clean=tr a-z A-Z",
                "-c",
                "filter.u.smudge=tr A-Z a-z",
                root.to_str().unwrap(),
                "clone",
            ],
        );
        assert_eq!(fs::read_to_string(clone.join("a.f")).unwrap(), "abc\n");
        let expanded = fs::read_to_string(clone.join("b.i")).unwrap();
        assert!(expanded.starts_with("$Id: "), "{expanded}");
        for name in ["a.f", "b.i", "plain", ".gitattributes"] {
            set_time(&clone.join(name));
        }
        ok("git", &clone, &["update-index", "-q", "--refresh"]);
        set_time(&clone.join(".git/index"));
        fs::write(clone.join("new"), "n\n").unwrap();
        ok(program, &clone, &["add", "new"]);
        let status = ok(program, &clone, &["status", "--porcelain"]);
        assert_eq!(status, "A  new\n", "{program}");
        ok(program, &clone, &["commit", "-q", "-a", "-m", "two"]);
        let changed = ok("git", &clone, &["show", "--format=", "--name-only", "HEAD"]);
        assert_eq!(changed, "new\n", "{program}");
    }
}
