//! `prune`, `gc`, `repack` and `maintenance` delete from the object store that
//! all worktrees share, so what any worktree still uses has to stay.
//!
//! Git behaviour: the walk starts from the `HEAD`, the index, the `HEAD` log
//! and the own refs of every worktree, whichever one the command runs in
//! (<https://git-scm.com/docs/git-worktree>).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

/// Exit code, output, messages.
fn run(cwd: &Path, args: &[&str], input: &str) -> (Option<i32>, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Prune Tester")
        .env("GIT_AUTHOR_EMAIL", "prune@example.com")
        .env("GIT_COMMITTER_NAME", "Prune Tester")
        .env("GIT_COMMITTER_EMAIL", "prune@example.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn arks");
    let _ = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes());
    let out = child.wait_with_output().expect("wait");
    let text = |b: Vec<u8>| String::from_utf8_lossy(&b).trim().to_string();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let (code, text, message) = run(cwd, args, "");
    assert_eq!(code, Some(0), "{args:?}: {message}");
    text
}

struct Repo {
    _dir: TempDir,
    main: PathBuf,
    linked: PathBuf,
    /// `(what it is, object)`: each is named by one worktree only.
    used: Vec<(&'static str, String)>,
    garbage: String,
}

/// Commit `name` on the detached `HEAD` of `tree`; returns the commit.
fn commit(tree: &Path, name: &str) -> String {
    fs::write(tree.join(name), format!("{name}\n")).unwrap();
    ok(tree, &["add", name]);
    ok(tree, &["commit", "-m", name]);
    ok(tree, &["rev-parse", "HEAD"])
}

/// Give `tree` work that nothing else names: `label` keeps the content apart.
fn own_work(tree: &Path, label: [&'static str; 6], used: &mut Vec<(&'static str, String)>) {
    ok(tree, &["checkout", "--detach"]);
    let base = ok(tree, &["rev-parse", "HEAD"]);
    let git_dir = PathBuf::from(ok(tree, &["rev-parse", "--absolute-git-dir"]));
    // A commit in one of the refs a worktree has for itself, and one a stopped
    // rebase names. Neither is in a log.
    for (what, file) in [
        (label[0], "refs/worktree/kept"),
        (label[1], "rebase-merge/orig-head"),
    ] {
        let oid = ok(
            tree,
            &["commit-tree", "-m", what, "-p", &base, "HEAD^{tree}"],
        );
        let path = git_dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{oid}\n")).unwrap();
        used.push((what, oid));
    }
    // Only the log still names this one.
    let logged = commit(tree, label[2]);
    ok(tree, &["reset", "--hard", &base]);
    used.push((label[2], logged));
    let head = commit(tree, label[3]);
    used.push((label[3], ok(tree, &["rev-parse", "HEAD^{tree}"])));
    used.push((label[4], head));
    fs::write(tree.join("staged"), format!("{}\n", label[5])).unwrap();
    ok(tree, &["add", "staged"]);
    used.push((label[5], ok(tree, &["rev-parse", ":staged"])));
}

fn repo(packed: bool) -> Repo {
    let dir = TempDir::new().unwrap();
    let main = dir.path().join("main");
    let linked = dir.path().join("linked");
    fs::create_dir_all(&main).unwrap();
    ok(&main, &["init", "-b", "main"]);
    commit(&main, "first");
    ok(
        &main,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    let mut used = Vec::new();
    own_work(
        &linked,
        [
            "linked: own ref",
            "linked: stopped rebase",
            "linked-log",
            "linked-tree",
            "linked: HEAD",
            "linked: staged",
        ],
        &mut used,
    );
    own_work(
        &main,
        [
            "main: own ref",
            "main: stopped rebase",
            "main-log",
            "main-tree",
            "main: HEAD",
            "main: staged",
        ],
        &mut used,
    );
    let (_, garbage, _) = run(&main, &["hash-object", "-w", "--stdin"], "garbage\n");
    if packed {
        let all = ok(
            &main,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname)",
            ],
        );
        let base = main.join(".git/objects/pack/pack");
        let (code, _, text) = run(&main, &["pack-objects", base.to_str().unwrap()], &all);
        assert_eq!(code, Some(0), "{text}");
        ok(&main, &["prune-packed"]);
    }
    Repo {
        _dir: dir,
        main,
        linked,
        used,
        garbage,
    }
}

fn present(repo: &Repo, oid: &str) -> bool {
    run(&repo.main, &["cat-file", "-e", oid], "").0 == Some(0)
}

fn missing(repo: &Repo) -> Vec<&'static str> {
    repo.used
        .iter()
        .filter(|(_, oid)| !present(repo, oid))
        .map(|(what, _)| *what)
        .collect()
}

fn check(packed: bool, args: &[&str]) {
    for in_linked in [false, true] {
        let repo = repo(packed);
        assert_eq!(missing(&repo), Vec::<&str>::new(), "before {args:?}");
        let cwd = if in_linked { &repo.linked } else { &repo.main };
        ok(cwd, args);
        assert_eq!(
            missing(&repo),
            Vec::<&str>::new(),
            "deleted by {args:?}, packed: {packed}, run in the linked worktree: {in_linked}"
        );
    }
}

#[test]
fn prune_keeps_what_any_worktree_uses() {
    check(false, &["prune"]);
    check(false, &["prune", "--expire=now"]);
}

#[test]
fn gc_keeps_what_any_worktree_uses() {
    check(false, &["gc", "--prune=now"]);
    check(true, &["gc", "--prune=now"]);
}

#[test]
fn repack_keeps_what_any_worktree_uses() {
    check(true, &["repack", "-a", "-d"]);
    check(false, &["repack", "-a", "-d"]);
}

#[test]
fn maintenance_keeps_what_any_worktree_uses() {
    for task in ["gc", "loose-objects", "incremental-repack"] {
        check(true, &["maintenance", "run", &format!("--task={task}")]);
    }
}

#[test]
fn a_locked_or_missing_worktree_still_counts() {
    let repo = repo(false);
    ok(
        &repo.main,
        &["worktree", "lock", repo.linked.to_str().unwrap()],
    );
    fs::remove_dir_all(&repo.linked).unwrap();
    ok(&repo.main, &["prune"]);
    assert_eq!(missing(&repo), Vec::<&str>::new());
}

#[test]
fn an_object_no_worktree_uses_is_still_deleted() {
    let repo = repo(false);
    assert!(present(&repo, &repo.garbage));
    ok(&repo.main, &["prune"]);
    assert!(!present(&repo, &repo.garbage));
}
