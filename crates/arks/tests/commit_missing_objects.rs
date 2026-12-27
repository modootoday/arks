//! A commit, and `write-tree` without `--missing-ok`, never name a file whose content the repository does not have.
//!
//! Primary: <https://git-scm.com/docs/git-write-tree> (`--missing-ok`),
//! <https://git-scm.com/docs/git-commit>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const NONE: &str = "1111111111111111111111111111111111111111";

fn arks(cwd: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    command
        .args(args)
        .current_dir(cwd)
        .env("HOME", cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A Tester")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A Tester")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env("ARKS", env!("CARGO_BIN_EXE_arks"))
        .output()
        .expect("spawn arks")
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let out = arks(cwd, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repository `name` with the files `a` and `d/b`.
fn repository(top: &Path, name: &str) -> std::path::PathBuf {
    let r = top.join(name);
    fs::create_dir_all(r.join("d")).unwrap();
    ok(&r, &["init", "-q", "-b", "main"]);
    fs::write(r.join("a"), "a\n").unwrap();
    fs::write(r.join("d/b"), format!("b of {name}\n")).unwrap();
    ok(&r, &["add", "a", "d"]);
    ok(&r, &["commit", "-qm", "one"]);
    r
}

fn stage(r: &Path, mode: &str, path: &str) {
    let entry = format!("{mode},{NONE},{path}");
    ok(r, &["update-index", "--add", "--cacheinfo", &entry]);
}

#[test]
fn a_tree_with_a_missing_object_is_refused() {
    let dir = TempDir::new().unwrap();
    // What is staged, and the file that is named.
    let rows: [(&[&str], &str); 4] = [
        (&["x"], "x"),
        (&["a0", "z0"], "a0"),
        (&["a0", "d/x"], "d/x"),
        (&["d/x", "d/y/z"], "d/y/z"),
    ];
    for (i, (staged, named)) in rows.into_iter().enumerate() {
        let r = repository(dir.path(), &format!("r{i}"));
        for path in staged {
            stage(&r, "100644", path);
        }
        let out = arks(&r, &["commit", "-qm", "two"]);
        let line = format!("error: invalid object 100644 {NONE} for '{named}'\n");
        let tree = arks(&r, &["write-tree"]);
        let words = format!("{line}fatal: git-write-tree: error building trees\n");
        assert_eq!(String::from_utf8_lossy(&tree.stderr), words);
        assert_eq!(tree.status.code(), Some(128), "{staged:?}");
        ok(&r, &["write-tree", "--missing-ok"]);
        let words = format!("{line}{line}error: Error building trees\n");
        assert_eq!(String::from_utf8_lossy(&out.stderr), words);
        assert_eq!(out.status.code(), Some(1), "{staged:?}");
        assert_eq!(ok(&r, &["log", "--format=%s"]), "one\n");
        // A commit of another file goes on.
        fs::write(r.join("a"), "more\n").unwrap();
        ok(&r, &["commit", "-qm", "two", "a"]);
        assert_eq!(ok(&r, &["ls-files", staged[0]]).trim(), staged[0]);
    }
}

#[test]
fn a_submodule_and_a_directory_without_a_change_need_no_object() {
    let dir = TempDir::new().unwrap();
    let r = repository(dir.path(), "r");
    stage(&r, "160000", "sub");
    ok(&r, &["commit", "-qm", "two"]);
    let blob = ok(&r, &["rev-parse", "HEAD:d/b"]);
    let (front, back) = blob.trim().split_at(2);
    fs::remove_file(r.join(".git/objects").join(front).join(back)).unwrap();
    fs::write(r.join("n"), "n\n").unwrap();
    ok(&r, &["add", "n"]);
    ok(&r, &["commit", "-qm", "three"]);
    assert_eq!(ok(&r, &["log", "--format=%s"]), "three\ntwo\none\n");
}

/// The hook leaves `GIT_INDEX_FILE` set, which names the index of the repository it runs for.
#[test]
#[cfg(unix)]
fn a_hook_makes_no_broken_commit_in_another_repository() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let r = repository(dir.path(), "r");
    let other = repository(dir.path(), "other");
    fs::write(other.join("new"), "new\n").unwrap();
    let hook = r.join(".git/hooks/pre-commit");
    fs::create_dir_all(r.join(".git/hooks")).unwrap();
    let text =
        "#!/bin/sh\nunset GIT_DIR GIT_WORK_TREE\ncd ../other && \"$ARKS\" commit -qm inner\n";
    fs::write(&hook, text).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(r.join("d/b"), "changed\n").unwrap();
    let out = arks(&r, &["commit", "-qam", "two"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("for 'd/b'\nerror: Error building trees\n"),
        "{err}"
    );
    assert_eq!(ok(&other, &["log", "--format=%s"]), "one\n");
    assert_eq!(ok(&r, &["log", "--format=%s"]), "one\n");
}

/// The entry would not come back, so nothing is saved and the edits stay in the work tree.
#[test]
fn a_stash_with_a_missing_object_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let r = repository(dir.path(), "r");
    fs::write(r.join("d/b"), "staged\n").unwrap();
    ok(&r, &["add", "d/b"]);
    let blob = ok(&r, &["rev-parse", ":d/b"]);
    let (front, back) = blob.trim().split_at(2);
    fs::remove_file(r.join(".git/objects").join(front).join(back)).unwrap();
    fs::write(r.join("d/b"), "edited\n").unwrap();
    fs::write(r.join("a"), "edited\n").unwrap();
    fs::write(r.join("new"), "new\n").unwrap();
    let line = format!("error: invalid object 100644 {} for 'd/b'\n", blob.trim());
    let words = format!("{line}Cannot save the current index state\n");
    let rows: [&[&str]; 9] = [
        &["stash"],
        &["stash", "--keep-index"],
        &["stash", "-u"],
        &["stash", "--staged"],
        &["stash", "push", "d/b"],
        &["stash", "push", "a"],
        &["stash", "push", "--keep-index", "a"],
        &["stash", "save", "w"],
        &["stash", "create"],
    ];
    for args in rows {
        let out = arks(&r, args);
        assert_eq!(String::from_utf8_lossy(&out.stderr), words, "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        // git 2.43.0 ends all of them with 1, 2.56.1 those with a word after `stash` with 128.
        assert!(matches!(out.status.code(), Some(1 | 128)), "{args:?}");
        assert_eq!(ok(&r, &["stash", "list"]), "", "{args:?}");
        for (path, text) in [("a", "edited\n"), ("d/b", "edited\n"), ("new", "new\n")] {
            assert_eq!(fs::read_to_string(r.join(path)).unwrap(), text, "{args:?}");
        }
    }
    let quiet = arks(&r, &["stash", "-q"]);
    assert_eq!(String::from_utf8_lossy(&quiet.stderr), line);
    ok(&r, &["checkout", "-q", "-b", "side"]);
    let rebase = arks(&r, &["rebase", "--autostash", "main"]);
    let words = format!("{words}fatal: Cannot autostash\n");
    assert_eq!(String::from_utf8_lossy(&rebase.stderr), words);
    assert_eq!(rebase.status.code(), Some(128));
    assert_eq!(fs::read_to_string(r.join("a")).unwrap(), "edited\n");
}
