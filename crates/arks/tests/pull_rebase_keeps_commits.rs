//! `pull --rebase` moves the branch last: a replay that stops leaves the
//! branch, `HEAD`, the index and the work tree as they were.
//!
//! Git behaviour: git-pull(1) `--rebase`, git-rebase(1). Git stops inside the
//! rebase; arks undoes it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Pull Tester")
        .env("GIT_AUTHOR_EMAIL", "pull@example.com")
        .env("GIT_COMMITTER_NAME", "Pull Tester")
        .env("GIT_COMMITTER_EMAIL", "pull@example.com")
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

/// `up` adds `n`; `main` adds `notes` and takes it out of the index again.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    let commit = |file: &str, subject: &str| {
        fs::write(root.join(file), format!("{subject}\n")).unwrap();
        out(&root, &["add", file]);
        out(&root, &["commit", "-qm", subject]);
    };
    commit("keep", "one");
    out(&root, &["switch", "-q", "-c", "up"]);
    commit("n", "upstream");
    out(&root, &["switch", "-q", "main"]);
    commit("notes", "add notes");
    out(&root, &["rm", "-q", "--cached", "notes"]);
    out(&root, &["commit", "-qm", "untrack notes"]);
    (dir, root)
}

#[test]
fn the_local_commits_stay_when_a_replayed_file_is_untracked() {
    let (_dir, root) = repo();
    fs::write(root.join("notes"), "edited since\n").unwrap();
    let head = out(&root, &["rev-parse", "HEAD"]);

    let run = arks(&root, &["pull", "--rebase", ".", "up"]);

    assert_eq!(run.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("'notes'"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(out(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(out(&root, &["rev-parse", "main"]), head);
    assert_eq!(out(&root, &["status", "--porcelain"]), "?? notes\n");
    assert_eq!(
        fs::read_to_string(root.join("notes")).unwrap(),
        "edited since\n"
    );
    assert!(!root.join("n").exists());
}

/// With the file out of the way the same pull goes through.
#[test]
fn the_pull_works_once_the_file_is_moved() {
    let (_dir, root) = repo();
    fs::rename(root.join("notes"), root.join("elsewhere")).unwrap();
    out(&root, &["pull", "--rebase", ".", "up"]);
    assert_eq!(
        out(&root, &["log", "--format=%s"]),
        "untrack notes\nadd notes\nupstream\none\n"
    );
    assert_eq!(out(&root, &["status", "--porcelain"]), "?? elsewhere\n");
}

fn commit(root: &Path, file: &str, text: &str, subject: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    out(root, &["add", file]);
    out(root, &["commit", "-qm", subject]);
}

/// `up` is one commit ahead of the common base, `main` has none of its own.
fn base() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    commit(&root, "keep", "keep\n", "one");
    commit(&root, "d/x", "1\n", "two");
    out(&root, &["switch", "-q", "-c", "up"]);
    commit(&root, "n", "n\n", "upstream");
    out(&root, &["switch", "-q", "main"]);
    (dir, root)
}

struct State(String, String, String, Vec<u8>, SystemTime);

fn state(root: &Path) -> State {
    State(
        out(root, &["rev-parse", "main"]),
        out(root, &["symbolic-ref", "HEAD"]),
        out(root, &["--no-optional-locks", "status", "--porcelain"]),
        fs::read(root.join(".git/index")).unwrap(),
        fs::metadata(root.join(".git/index"))
            .unwrap()
            .modified()
            .unwrap(),
    )
}

fn assert_same(root: &Path, before: &State) {
    let now = state(root);
    assert_eq!(now.0, before.0, "the branch");
    assert_eq!(now.1, before.1, "HEAD");
    assert_eq!(now.2, before.2, "status");
    assert!(now.3 == before.3, "the index file");
    // Entries as young as the index are recognised by its time (#1338).
    assert_eq!(now.4, before.4, "the time of the index file");
}

fn log(root: &Path) -> String {
    out(root, &["log", "--format=%s"])
}

#[test]
fn a_finished_pull_leaves_reflog_entries_and_orig_head() {
    let (_dir, root) = base();
    commit(&root, "l", "l\n", "local");
    let old = out(&root, &["rev-parse", "HEAD"]);
    out(&root, &["pull", "--rebase", ".", "up"]);
    assert_eq!(log(&root), "local\nupstream\ntwo\none\n");
    assert_eq!(out(&root, &["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    assert_eq!(out(&root, &["rev-parse", "main@{1}"]), old);
    assert_eq!(out(&root, &["rev-parse", "ORIG_HEAD"]), old);
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
}

/// Stops at the second commit, for want of an identity.
#[test]
fn a_replay_that_fails_puts_everything_back() {
    let (_dir, root) = base();
    commit(&root, "l", "l\n", "local");
    out(&root, &["rm", "-q", "d/x"]);
    out(&root, &["commit", "-qm", "drop"]);
    let before = state(&root);
    let run = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args([
            "-c",
            "user.useConfigOnly=true",
            "pull",
            "--rebase",
            ".",
            "up",
        ])
        .current_dir(&root)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("none"))
        .env_remove("GIT_AUTHOR_NAME")
        .env_remove("GIT_AUTHOR_EMAIL")
        .env_remove("GIT_COMMITTER_NAME")
        .env_remove("GIT_COMMITTER_EMAIL")
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert_same(&root, &before);
    assert!(root.join("l").exists() && !root.join("n").exists());
}

/// The filter that fails stops the checkout of upstream half way.
#[cfg(unix)]
#[test]
fn a_required_filter_that_fails_leaves_the_branch() {
    let (_dir, root) = base();
    out(&root, &["switch", "-q", "up"]);
    commit(&root, ".gitattributes", "*.f filter=no\n", "attributes");
    commit(&root, "z.f", "z\n", "filtered");
    out(&root, &["switch", "-q", "main"]);
    commit(&root, "l", "l\n", "local");
    out(&root, &["config", "filter.no.smudge", "false"]);
    out(&root, &["config", "filter.no.clean", "false"]);
    out(&root, &["config", "filter.no.required", "true"]);
    let before = state(&root);
    let run = arks(&root, &["pull", "--rebase", ".", "up"]);
    assert!(!run.status.success());
    assert_same(&root, &before);
    assert!(!root.join("z.f").exists() && !root.join("n").exists());
}

#[test]
fn a_held_index_lock_leaves_the_branch() {
    for local in [false, true] {
        let (_dir, root) = base();
        if local {
            commit(&root, "l", "l\n", "local");
        }
        let before = state(&root);
        fs::write(root.join(".git/index.lock"), "").unwrap();
        let run = arks(&root, &["pull", "--rebase", ".", "up"]);
        assert!(!run.status.success());
        fs::remove_file(root.join(".git/index.lock")).unwrap();
        assert_same(&root, &before);
        assert!(!root.join("n").exists(), "local commit: {local}");
    }
}

/// The replay stops at an untracked file: that file and its neighbour stay.
#[test]
fn an_untracked_file_survives_the_way_back() {
    let (_dir, root) = base();
    commit(&root, "p/q", "q\n", "add p/q");
    out(&root, &["rm", "-q", "p/q"]);
    out(&root, &["commit", "-qm", "drop p/q"]);
    fs::create_dir_all(root.join("p")).unwrap();
    fs::write(root.join("p/q"), "mine\n").unwrap();
    fs::write(root.join("p/other"), "mine too\n").unwrap();
    let before = state(&root);
    let run = arks(&root, &["pull", "--rebase", ".", "up"]);
    assert_eq!(run.status.code(), Some(1));
    assert_same(&root, &before);
    assert_eq!(fs::read_to_string(root.join("p/q")).unwrap(), "mine\n");
    assert_eq!(
        fs::read_to_string(root.join("p/other")).unwrap(),
        "mine too\n"
    );
}

/// As in Git: a file that becomes a directory and the other way round, an
/// empty commit, an empty directory and ignored files in the way.
#[test]
fn replays_that_git_does_too() {
    let (_dir, root) = base();
    commit(&root, "o", "o\n", "file");
    out(&root, &["rm", "-q", "o"]);
    commit(&root, "o/x", "x\n", "directory");
    out(&root, &["rm", "-q", "-r", "d"]);
    let _ = fs::remove_dir(root.join("d"));
    commit(&root, "d", "file\n", "d is a file");
    out(&root, &["commit", "-q", "--allow-empty", "-m", "empty"]);
    commit(&root, "e", "e\n", "add e");
    out(&root, &["rm", "-q", "e"]);
    commit(&root, "i/x", "i\n", "add i/x");
    out(&root, &["rm", "-q", "-r", "i"]);
    out(&root, &["commit", "-qm", "drop i"]);
    let _ = fs::remove_dir(root.join("i"));
    fs::create_dir(root.join("e")).unwrap();
    fs::write(root.join("i"), "ignored\n").unwrap();
    fs::write(root.join(".git/info/exclude"), "i\n").unwrap();

    out(&root, &["pull", "--rebase", ".", "up"]);

    assert_eq!(
        log(&root),
        "drop i\nadd i/x\nadd e\nempty\nd is a file\ndirectory\nfile\nupstream\ntwo\none\n"
    );
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
    assert_eq!(fs::read_to_string(root.join("d")).unwrap(), "file\n");
    assert_eq!(fs::read_to_string(root.join("o/x")).unwrap(), "x\n");
}

/// A local directory where upstream has a file is a conflict.
#[test]
fn a_directory_in_the_place_of_an_upstream_file_comes_back() {
    let (_dir, root) = base();
    commit(&root, "n/x", "x\n", "directory n");
    let before = state(&root);
    let run = arks(&root, &["pull", "--rebase", ".", "up"]);
    assert!(!run.status.success());
    assert_same(&root, &before);
    assert_eq!(fs::read_to_string(root.join("n/x")).unwrap(), "x\n");
}

/// A held index lock stops the pull before an edit is stashed and before an
/// ignored file gives way.
#[test]
fn a_held_index_lock_stops_before_anything_is_touched() {
    for (edit, code) in [(false, 1), (true, 128)] {
        let (_dir, root) = base();
        commit(&root, "l", "l\n", "local");
        fs::write(root.join(".git/info/exclude"), "n\n").unwrap();
        fs::write(root.join("n"), "ignored\n").unwrap();
        if edit {
            fs::write(root.join("keep"), "edit\n").unwrap();
            fs::write(root.join("staged"), "staged\n").unwrap();
            out(&root, &["add", "staged"]);
        }
        let before = state(&root);
        fs::write(root.join(".git/index.lock"), "").unwrap();
        let run = arks(&root, &["pull", "--rebase", "--autostash", ".", "up"]);
        fs::remove_file(root.join(".git/index.lock")).unwrap();
        assert_eq!(run.status.code(), Some(code));
        assert_same(&root, &before);
        assert_eq!(fs::read_to_string(root.join("n")).unwrap(), "ignored\n");
        assert_eq!(out(&root, &["stash", "list"]), "");
        assert_eq!(root.join("staged").exists(), edit);
    }
}
