//! Which work tree `worktree remove`, `move`, `lock` and `unlock` take.
//!
//! Git behaviour: <https://git-scm.com/docs/git-worktree> (`<worktree>`): the last parts of its
//! path when they are unique, else its path. The rest is what git 2.43.0 and 2.56.1 do.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// Exit code and messages.
fn run(cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
    let settings = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", settings)
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .expect("spawn arks");
    let message = String::from_utf8_lossy(&out.stderr).trim_end().to_string();
    (out.status.code(), message)
}

fn ok(cwd: &Path, args: &[&str]) {
    let (code, message) = run(cwd, args);
    assert_eq!(code, Some(0), "{args:?}: {message}");
}

/// `main` with the work trees `a/w` and `b/w`, whose records are `w` and `w1`. Each of the two
/// has a file that is recorded nowhere.
struct Repo {
    dir: TempDir,
}

impl Repo {
    fn new() -> Self {
        let repo = Self {
            dir: TempDir::new().unwrap(),
        };
        let main = repo.path("main");
        fs::create_dir(&main).unwrap();
        ok(&main, &["init", "-q", "-b", "main"]);
        ok(&main, &["commit", "-q", "--allow-empty", "-m", "one"]);
        for tree in ["a/w", "b/w1"] {
            fs::create_dir(repo.path(&tree[..1])).unwrap();
            let tree = format!("../{tree}");
            ok(&main, &["worktree", "add", "-q", "--detach", &tree]);
        }
        // git names the record of the second `w` like this by itself.
        fs::rename(repo.path("b/w1"), repo.path("b/w")).unwrap();
        let git_file = repo.path("b/w/.git").display().to_string();
        let git_file = git_file.replace(std::path::MAIN_SEPARATOR, "/");
        let record = main.join(".git/worktrees/w1/gitdir");
        fs::write(record, git_file + "\n").unwrap();
        for dir in ["a", "b"] {
            fs::write(repo.path(dir).join("w/mine"), dir).unwrap();
        }
        repo
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Which of the two work trees are there, with their files.
    fn left(&self) -> Vec<&'static str> {
        let is_whole = |dir: &&str| {
            fs::read_to_string(self.path(dir).join("w/mine")).is_ok_and(|t| t == **dir)
        };
        ["a", "b"].into_iter().filter(is_whole).collect()
    }
}

#[test]
fn the_named_work_tree_is_removed_and_no_other() {
    for (from, name) in [
        ("main", "../b/w"),
        ("main", "../b/w/"),
        ("main", "b/w"),
        ("main", "../a/../b/w"),
        ("main/.git", "../../b/w"),
        ("a/w", "../../b/w"),
    ] {
        let repo = Repo::new();
        ok(&repo.path(from), &["worktree", "remove", "--force", name]);
        assert_eq!(repo.left(), ["a"], "{name} from {from}");
        assert!(!repo.path("b/w").exists(), "{name} from {from}");
    }
}

/// From inside of it, by the name `.`.
#[test]
#[cfg_attr(windows, ignore = "Windows keeps a directory in which a program runs")]
fn the_work_tree_around_the_command_is_removed() {
    let repo = Repo::new();
    ok(&repo.path("b/w"), &["worktree", "remove", "--force", "."]);
    assert_eq!(repo.left(), ["a"]);
    assert!(!repo.path("b/w").exists());
}

#[test]
fn a_name_of_no_work_tree_or_of_two_is_refused() {
    let repo = Repo::new();
    let main = repo.path("main");
    let absolute = repo.path("no/w");
    let absolute = absolute.to_str().unwrap();
    for name in [
        "w", "w1", "../w", "../no/w", "no/w", "/w", "b//w", "", absolute,
    ] {
        for args in [
            &["remove", "--force", name][..],
            &["move", name, "../new"],
            &["lock", name],
            &["unlock", name],
        ] {
            let refused = format!("fatal: '{name}' is not a working tree");
            let got = run(&main, &[&["worktree"], args].concat());
            assert_eq!(got, (Some(128), refused), "{args:?}");
        }
    }
    assert_eq!(repo.left(), ["a", "b"]);
}

#[test]
fn the_main_work_tree_is_refused() {
    let repo = Repo::new();
    let is_main = |name: &str| (Some(128), format!("fatal: '{name}' is a main working tree"));
    let no_lock = "fatal: The main working tree cannot be locked or unlocked";
    for (from, name) in [("main", "."), ("a/w", "../../main"), ("a/w", "main")] {
        let from = repo.path(from);
        let force = ["worktree", "remove", "--force", name];
        assert_eq!(run(&from, &force), is_main(name));
        assert_eq!(
            run(&from, &["worktree", "move", name, "../n"]),
            is_main(name)
        );
        for verb in ["lock", "unlock"] {
            let got = run(&from, &["worktree", verb, name]);
            assert_eq!(got, (Some(128), no_lock.to_string()));
        }
    }
    assert!(repo.path("main/.git").is_dir());
}

#[test]
fn lock_unlock_and_move_take_the_named_one() {
    let repo = Repo::new();
    let main = repo.path("main");
    let is_locked = |id: &str| main.join(".git/worktrees").join(id).join("locked").exists();
    ok(&main, &["worktree", "lock", "../b/w"]);
    assert_eq!((is_locked("w"), is_locked("w1")), (false, true));
    ok(&main, &["worktree", "lock", "../a/w"]);
    ok(&main, &["worktree", "unlock", "b/w"]);
    assert_eq!((is_locked("w"), is_locked("w1")), (true, false));
    ok(&main, &["worktree", "move", "../b/w", "../new"]);
    assert_eq!(repo.left(), ["a"]);
    assert_eq!(fs::read_to_string(repo.path("new/mine")).unwrap(), "b");
}

#[test]
fn a_work_tree_that_is_gone_is_found_by_its_path() {
    let repo = Repo::new();
    let main = repo.path("main");
    fs::remove_dir_all(repo.path("b/w")).unwrap();
    ok(&main, &["worktree", "remove", "../b/w"]);
    assert_eq!(repo.left(), ["a"]);
    assert!(main.join(".git/worktrees/w").is_dir());
    assert!(!main.join(".git/worktrees/w1").exists());
}

/// As git 2.56.1; git 2.43.0 does not know such a record.
#[test]
fn a_relative_path_in_the_record_starts_there() {
    let repo = Repo::new();
    let main = repo.path("main");
    let record = main.join(".git/worktrees/w1/gitdir");
    fs::write(record, "../../../../b/w/.git\n").unwrap();
    ok(&main, &["worktree", "remove", "--force", "../b/w"]);
    assert_eq!(repo.left(), ["a"]);
    assert!(!repo.path("b/w").exists());
}

#[cfg(unix)]
#[test]
fn a_link_above_the_work_tree_leads_to_it() {
    let repo = Repo::new();
    std::os::unix::fs::symlink("b", repo.path("link")).unwrap();
    let main = repo.path("main");
    ok(&main, &["worktree", "remove", "--force", "../link/w"]);
    assert_eq!(repo.left(), ["a"]);
}
