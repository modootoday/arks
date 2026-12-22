//! `bisect start` during a bisect begins again from where that one was started.
//!
//! Git behaviour: git-bisect(1); the steps were measured with git 2.43.0.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Bisect Tester")
        .env("GIT_AUTHOR_EMAIL", "bisect@example.com")
        .env("GIT_COMMITTER_NAME", "Bisect Tester")
        .env("GIT_COMMITTER_EMAIL", "bisect@example.com")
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

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// `c1` to `c8` in one line; every commit changes `c` and adds `f<n>`. The
/// bisect that runs was started on `main` and tests `c4`.
fn bisecting() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    for n in 1..=8 {
        fs::write(root.join("c"), format!("{n}\n")).unwrap();
        fs::write(root.join(format!("f{n}")), "x\n").unwrap();
        out(&root, &["add", "c", &format!("f{n}")]);
        out(&root, &["commit", "-qm", &format!("c{n}")]);
    }
    out(&root, &["bisect", "start", "HEAD", "HEAD~7"]);
    assert_eq!(head(&root), "c4");
    (dir, root)
}

fn head(root: &Path) -> String {
    out(root, &["log", "-1", "--format=%s"]).trim().into()
}

fn marks(root: &Path) -> String {
    out(
        root,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/bisect",
        ],
    )
}

#[test]
fn a_second_start_goes_back_and_begins_again() {
    let (_dir, root) = bisecting();
    out(&root, &["bisect", "start"]);
    assert_eq!(out(&root, &["branch", "--show-current"]), "main\n");
    assert_eq!(marks(&root), "");

    out(&root, &["bisect", "start", "main", "main~3"]);
    assert_eq!(head(&root), "c7");
    out(&root, &["bisect", "reset"]);
    assert_eq!(out(&root, &["branch", "--show-current"]), "main\n");
}

#[test]
fn an_unknown_commit_leaves_the_bisect_as_it_is() {
    let (_dir, root) = bisecting();
    let before = marks(&root);
    assert!(
        !arks(&root, &["bisect", "start", "main", "nope", "--"])
            .status
            .success()
    );
    assert_eq!((head(&root), marks(&root)), ("c4".into(), before));
}

#[test]
fn a_change_in_the_way_leaves_the_bisect_as_it_is() {
    let (_dir, root) = bisecting();
    let before = marks(&root);
    fs::write(root.join("c"), "edited\n").unwrap();
    for (args, text) in [
        (
            &["bisect", "start", "main", "main~3"][..],
            "checking out 'main' failed",
        ),
        (
            &["bisect", "reset"],
            "could not check out original HEAD 'main'",
        ),
    ] {
        let o = arks(&root, args);
        assert_eq!(o.status.code(), Some(1));
        assert!(stderr(&o).contains(text), "{}", stderr(&o));
        assert!(!stderr(&o).contains("Switched to"), "{}", stderr(&o));
        assert_eq!((head(&root), marks(&root)), ("c4".into(), before.clone()));
        assert_eq!(fs::read_to_string(root.join("c")).unwrap(), "edited\n");
    }
}

#[test]
fn a_change_elsewhere_is_carried_over() {
    let (_dir, root) = bisecting();
    fs::write(root.join("f1"), "edited\n").unwrap();
    out(&root, &["bisect", "start", "main", "main~3"]);
    assert_eq!(head(&root), "c7");
    assert_eq!(fs::read_to_string(root.join("f1")).unwrap(), "edited\n");
}

#[test]
fn a_bisect_from_a_detached_head_goes_back_to_its_commit() {
    let (_dir, root) = bisecting();
    out(&root, &["bisect", "reset"]);
    out(&root, &["checkout", "-q", "--detach", "main~1"]);
    out(&root, &["bisect", "start", "main", "main~7"]);
    out(&root, &["bisect", "start", "main", "main~4"]);
    let reset = arks(&root, &["bisect", "reset"]);
    assert!(
        stderr(&reset).contains("HEAD is now at"),
        "{}",
        stderr(&reset)
    );
    assert_eq!(head(&root), "c7");
    assert_eq!(out(&root, &["branch", "--show-current"]), "");
}

#[test]
fn the_branch_of_the_bisect_stays() {
    let (_dir, root) = bisecting();
    let delete = arks(&root, &["branch", "-D", "main"]);
    assert_eq!(delete.status.code(), Some(1));
    assert!(
        stderr(&delete).contains("used by worktree"),
        "{}",
        stderr(&delete)
    );
    let rename = arks(&root, &["branch", "-m", "main", "other"]);
    assert_eq!(rename.status.code(), Some(128));
    assert!(
        stderr(&rename).contains("is being bisected at"),
        "{}",
        stderr(&rename)
    );
    out(&root, &["bisect", "reset"]);
    assert_eq!(head(&root), "c8");
}
