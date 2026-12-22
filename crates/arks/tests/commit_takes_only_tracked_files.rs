//! `commit <path>` takes only tracked files, and a commit that is not made
//! leaves the index as it was.
//!
//! Git behaviour: git-commit(1), `<pathspec>`, `--only`, `--include`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Path Tester")
        .env("GIT_AUTHOR_EMAIL", "path@example.com")
        .env("GIT_COMMITTER_NAME", "Path Tester")
        .env("GIT_COMMITTER_EMAIL", "path@example.com")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// `a`, `s/c` and `s/del` are committed; `new` and `s/new` are untracked.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("s")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    for f in ["a", "s/c", "s/del"] {
        fs::write(root.join(f), "1\n").unwrap();
    }
    out(&root, &["add", "."]);
    out(&root, &["commit", "-qm", "one"]);
    for f in ["new", "s/new"] {
        fs::write(root.join(f), "untracked\n").unwrap();
    }
    (dir, root)
}

fn committed(root: &Path) -> String {
    out(root, &["show", "--name-status", "--format=", "HEAD"]).replace('\t', " ")
}

fn status(root: &Path) -> String {
    out(root, &["status", "--porcelain"])
}

#[test]
fn a_directory_takes_the_tracked_files_below_it() {
    for args in [
        &["s"][..],
        &["."],
        &["-o", "s"],
        &["-i", "s"],
        &["s/*"],
        &["s/c", "s"],
    ] {
        let (_dir, root) = repo();
        fs::write(root.join("s/c"), "2\n").unwrap();
        fs::remove_file(root.join("s/del")).unwrap();
        out(&root, &[&["commit", "-qm", "two"], args].concat());
        assert_eq!(committed(&root), "M s/c\nD s/del\n", "{args:?}");
        assert_eq!(status(&root), "?? new\n?? s/new\n", "{args:?}");
    }
}

#[test]
fn a_dot_in_a_subdirectory_means_that_directory() {
    let (_dir, root) = repo();
    fs::write(root.join("s/c"), "2\n").unwrap();
    fs::write(root.join("a"), "2\n").unwrap();
    out(&root.join("s"), &["commit", "-qm", "two", "."]);
    assert_eq!(committed(&root), "M s/c\n");
    assert_eq!(status(&root), " M a\n?? new\n?? s/new\n");
}

#[test]
fn without_a_tracked_change_there_is_no_commit() {
    let (_dir, root) = repo();
    let index = fs::read(root.join(".git/index")).unwrap();
    let run = arks(&root, &["commit", "-m", "two", "s"]);
    assert_eq!(run.status.code(), Some(1));
    let text = String::from_utf8_lossy(&run.stdout);
    assert!(
        text.contains("nothing added to commit but untracked files present"),
        "{text}"
    );
    assert_eq!(out(&root, &["log", "--format=%s"]), "one\n");
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

#[test]
fn staged_new_files_in_the_directory_go_in() {
    let (_dir, root) = repo();
    out(&root, &["add", "s/new"]);
    fs::write(root.join("s/intent"), "i\n").unwrap();
    out(&root, &["add", "-N", "s/intent"]);
    out(&root, &["add", "new"]);
    out(&root, &["commit", "-qm", "two", "s"]);
    assert_eq!(committed(&root), "A s/intent\nA s/new\n");
    assert_eq!(status(&root), "A  new\n");
}

#[test]
fn a_file_that_only_head_has() {
    let (_dir, root) = repo();
    out(&root, &["rm", "-q", "--cached", "s/del"]);
    fs::write(root.join("s/del"), "2\n").unwrap();
    // Named, it is tracked again; with `--include` its removal is committed.
    out(&root, &["commit", "-qm", "two", "s/del"]);
    assert_eq!(committed(&root), "M s/del\n");
    out(&root, &["rm", "-q", "--cached", "s/del"]);
    out(&root, &["commit", "-qm", "three", "-i", "s"]);
    assert_eq!(committed(&root), "D s/del\n");
    assert!(root.join("s/del").exists());
}

#[test]
fn include_goes_on_without_a_path_the_index_does_not_have() {
    let (_dir, root) = repo();
    fs::write(root.join("a"), "2\n").unwrap();
    out(&root, &["add", "a"]);
    out(&root, &["commit", "-qm", "two", "-i", "new"]);
    assert_eq!(committed(&root), "M a\n");
    assert_eq!(status(&root), "?? new\n?? s/new\n");
    let run = arks(&root, &["commit", "-m", "x", "new"]);
    assert_eq!(run.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&run.stderr)
            .contains("pathspec 'new' did not match any file(s) known to git")
    );
}

#[cfg(unix)]
#[test]
fn a_refused_commit_leaves_the_index() {
    use std::os::unix::fs::PermissionsExt;
    for hook in ["pre-commit", "commit-msg"] {
        for args in [&["s"][..], &["-i", "s"], &["-a"], &["--amend", "s"]] {
            let (_dir, root) = repo();
            fs::write(root.join("s/c"), "2\n").unwrap();
            fs::write(root.join("a"), "2\n").unwrap();
            out(&root, &["add", "a"]);
            fs::write(root.join("a"), "3\n").unwrap();
            let path = root.join(".git/hooks").join(hook);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            let before = out(&root, &["ls-files", "-s"]);
            let run = arks(&root, &[&["commit", "-m", "two"], args].concat());
            assert_eq!(run.status.code(), Some(1), "{hook} {args:?}");
            assert_eq!(out(&root, &["ls-files", "-s"]), before, "{hook} {args:?}");
            assert_eq!(out(&root, &["log", "--format=%s"]), "one\n");
        }
    }
}

/// A tracked file whose place an untracked directory has taken.
#[test]
fn a_directory_in_the_place_of_a_tracked_file() {
    for (args, code) in [(&["a"][..], 128), (&["."], 128), (&["-i", "a"], 0)] {
        let (_dir, root) = repo();
        fs::remove_file(root.join("a")).unwrap();
        fs::create_dir(root.join("a")).unwrap();
        fs::write(root.join("a/u"), "untracked\n").unwrap();
        fs::write(root.join("s/c"), "2\n").unwrap();
        let index = fs::read(root.join(".git/index")).unwrap();
        let run = arks(&root, &[&["commit", "-qm", "two"], args].concat());
        assert_eq!(run.status.code(), Some(code), "{args:?}");
        if code == 0 {
            assert_eq!(committed(&root), "D a\n");
            continue;
        }
        assert_eq!(
            String::from_utf8_lossy(&run.stderr),
            "error: 'a' does not have a commit checked out\nfatal: updating files failed\n"
        );
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(out(&root, &["log", "--format=%s"]), "one\n");
    }
}

/// Outside a merge: a conflicted file that was removed is committed as removed.
#[test]
fn a_removed_conflicted_file_is_committed_as_removed() {
    for args in [&["s/c"][..], &["."], &["s"], &["-i", "s"]] {
        let (_dir, root) = repo();
        out(&root, &["switch", "-q", "-c", "side"]);
        fs::write(root.join("s/c"), "side\n").unwrap();
        out(&root, &["commit", "-qm", "side", "s/c"]);
        out(&root, &["switch", "-q", "main"]);
        fs::write(root.join("s/c"), "main\n").unwrap();
        out(&root, &["commit", "-qm", "main", "s/c"]);
        assert!(!arks(&root, &["merge", "side"]).status.success());
        let _ = fs::remove_file(root.join(".git/MERGE_HEAD"));
        fs::remove_file(root.join("s/c")).unwrap();
        out(&root, &[&["commit", "-qm", "two"], args].concat());
        assert_eq!(committed(&root), "D s/c\n", "{args:?}");
        assert_eq!(out(&root, &["ls-files", "-u"]), "");
    }
}
