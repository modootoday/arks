//! `arks ws remove` without `--force` keeps a workspace with changes, and one whose state cannot
//! be read (#2058).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.3 item 3.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    let settings = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "arks")
        .env("ARKS_ACTOR", "tester")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", settings)
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .expect("spawn arks")
}

fn ok(cwd: &Path, args: &[&str]) {
    let out = arks(cwd, args);
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {message}");
}

/// `main` with a commit of `file`, and its workspace `one`.
struct Repo {
    _dir: TempDir,
    main: PathBuf,
    workspace: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let (main, workspace) = (dir.path().join("main"), dir.path().join("one"));
        fs::create_dir(&main).unwrap();
        ok(&main, &["init", "-q", "-b", "main"]);
        fs::write(main.join("file"), "one\n").unwrap();
        ok(&main, &["add", "file"]);
        ok(&main, &["commit", "-q", "-m", "one"]);
        let place = workspace.display().to_string();
        let spawn = ["ws", "spawn", "one", "--physical", "--dir", &place];
        ok(&main, &spawn);
        assert!(workspace.join(".git").is_file());
        Self {
            _dir: dir,
            main,
            workspace,
        }
    }

    /// The directory of the workspace below `.git/worktrees`.
    fn record(&self) -> PathBuf {
        let records = fs::read_dir(self.main.join(".git/worktrees")).unwrap();
        let records: Vec<_> = records.map(|entry| entry.unwrap().path()).collect();
        assert_eq!(records.len(), 1, "{records:?}");
        records[0].clone()
    }

    fn edit(&self) {
        fs::write(self.workspace.join("file"), "edit\n").unwrap();
    }
}

type State = (&'static str, fn(&Repo));

#[test]
fn what_is_changed_or_cannot_be_read_is_kept() {
    let states: [State; 7] = [
        ("contains modified", |repo| repo.edit()),
        ("contains modified", |repo| {
            repo.edit();
            ok(&repo.workspace, &["add", "file"]);
        }),
        ("cannot tell", |repo| {
            repo.edit();
            fs::write(repo.record().join("index"), "junk").unwrap();
        }),
        ("cannot tell", |repo| {
            repo.edit();
            fs::write(repo.record().join("HEAD"), "junk").unwrap();
        }),
        ("does not exist", |repo| {
            repo.edit();
            fs::remove_file(repo.workspace.join(".git")).unwrap();
        }),
        ("cannot tell", |repo| {
            repo.edit();
            fs::write(repo.workspace.join(".git"), "junk").unwrap();
        }),
        ("of another repository", |repo| {
            repo.edit();
            fs::remove_file(repo.workspace.join(".git")).unwrap();
            ok(&repo.workspace, &["init", "-q"]);
            ok(&repo.workspace, &["add", "file"]);
            ok(&repo.workspace, &["commit", "-q", "-m", "mine"]);
        }),
    ];
    for (i, (why, prepare)) in states.into_iter().enumerate() {
        let repo = Repo::new();
        prepare(&repo);
        let out = arks(&repo.main, &["ws", "remove", "one"]);
        let message = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "state {i}: {message}");
        assert!(message.contains(why), "state {i}: {message}");
        let kept = fs::read_to_string(repo.workspace.join("file")).unwrap();
        assert_eq!(kept, "edit\n", "state {i}");
        assert!(repo.record().join("gitdir").is_file(), "state {i}");

        // The workspace is still known, and goes when that is asked for.
        ok(&repo.main, &["ws", "remove", "one", "--force"]);
        assert!(!repo.workspace.exists(), "state {i}");
    }
}

/// `worktree move` leaves the old place in the record of the workspace (#2060).
#[test]
fn a_moved_workspace_with_changes_is_kept() {
    let repo = Repo::new();
    let moved = repo.main.with_file_name("moved");
    let (from, to) = (repo.workspace.to_str().unwrap(), moved.to_str().unwrap());
    ok(&repo.main, &["worktree", "move", from, to]);
    fs::write(moved.join("file"), "edit\n").unwrap();
    ok(&moved, &["add", "file"]);
    let out = arks(&repo.main, &["ws", "remove", "one"]);
    let message = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{message}");
    assert!(message.contains("contains modified"), "{message}");
    assert!(repo.record().join("index").is_file());

    ok(&moved, &["reset", "-q", "--hard"]);
    ok(&repo.main, &["ws", "remove", "one"]);
    assert!(!repo.main.join(".git/worktrees/one").exists());
}

/// The repository around the directory ignores it, so for that one nothing is changed.
#[test]
fn a_repository_around_the_workspace_does_not_answer_for_it() {
    let repo = Repo::new();
    let exclude = repo.main.join(".git/info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(exclude, "/inner\n").unwrap();
    let spawn = ["ws", "spawn", "two", "--physical", "--dir", "inner"];
    ok(&repo.main, &spawn);
    let inner = repo.main.join("inner");
    fs::write(inner.join("mine"), "mine").unwrap();
    fs::remove_file(inner.join(".git")).unwrap();
    let out = arks(&repo.main, &["ws", "remove", "two"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(fs::read_to_string(inner.join("mine")).unwrap(), "mine");
}

#[test]
fn a_clean_a_kept_and_a_missing_workspace_go() {
    let repo = Repo::new();
    ok(&repo.main, &["ws", "remove", "one"]);
    assert!(!repo.workspace.exists());

    let repo = Repo::new();
    repo.edit();
    fs::write(repo.record().join("index"), "junk").unwrap();
    ok(&repo.main, &["ws", "remove", "one", "--keep-files"]);
    let kept = fs::read_to_string(repo.workspace.join("file")).unwrap();
    assert_eq!(kept, "edit\n");

    for empty in [false, true] {
        let repo = Repo::new();
        fs::remove_dir_all(&repo.workspace).unwrap();
        if empty {
            fs::create_dir(&repo.workspace).unwrap();
        }
        ok(&repo.main, &["ws", "remove", "one"]);
    }
}
