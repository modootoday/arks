//! `--abort` and `--skip` when a directory stands in the place of a file (#1600), compared with
//! git.
//! Cite: <https://git-scm.com/docs/git-merge> (`--abort`), <https://git-scm.com/docs/git-reset>
//! (`--merge`).

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

/// What is in the place of `c`.
#[derive(Clone, Copy, Debug)]
enum Place {
    Empty,
    Ignored,
    Untracked,
    Both,
    Staged,
    File,
}

/// `start` stops at a conflict in `x`, `c` leaves the index and `place` comes in its place, then
/// `args`: the exit code, the status, the index and what is there.
fn result(
    program: &str,
    start: &[&str],
    place: Place,
    args: &[&str],
) -> (Option<i32>, Vec<String>) {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    let git = |args: &[&str]| run("git", dir, args);
    let commit = |text: &str| {
        fs::write(dir.join("x"), text).unwrap();
        git(&["add", "."]);
        assert_eq!(git(&["commit", "-qm", text]).0, Some(0));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "core.autocrlf", "false"]);
    fs::write(dir.join("c"), "c\n").unwrap();
    fs::write(dir.join(".gitignore"), "*.o\n").unwrap();
    commit("base");
    git(&["checkout", "-q", "-b", "side"]);
    commit("side");
    git(&["checkout", "-q", "main"]);
    commit("main");
    assert_eq!(git(start).0, Some(1), "{start:?}");
    git(&["rm", "-q", "--cached", "c"]);
    if !matches!(place, Place::File) {
        fs::remove_file(dir.join("c")).unwrap();
        fs::create_dir_all(dir.join("c/d")).unwrap();
    }
    let write = |name: &str| fs::write(dir.join(name), "mine\n").unwrap();
    match place {
        Place::Empty => {}
        Place::Ignored => ["c/a.o", "c/d/b.o"].into_iter().for_each(write),
        Place::Untracked => write("c/d/u"),
        Place::Both => ["c/a.o", "c/d/u"].into_iter().for_each(write),
        Place::Staged => {
            write("c/d/s");
            git(&["add", "c/d/s"]);
        }
        Place::File => write("c"),
    }
    let code = run(program, dir, args).0;
    let mut all = vec![
        git(&["status", "--porcelain", "--ignored", "-uall"]).1,
        git(&["ls-files", "-s"]).1,
        git(&["log", "--format=%H", "-1"]).1,
    ];
    for name in ["c", "c/a.o", "c/d/b.o", "c/d/u", "c/d/s", "x"] {
        all.push(format!("{:?}", fs::read_to_string(dir.join(name)).ok()));
    }
    for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
        all.push(format!("{name} {}", dir.join(".git").join(name).exists()));
    }
    (code, all)
}

fn both(start: &[&str], args: &[&str]) {
    for place in [
        Place::Empty,
        Place::Ignored,
        Place::Untracked,
        Place::Both,
        Place::Staged,
        Place::File,
    ] {
        let as_git = result("git", start, place, args);
        assert_eq!(
            result(ARKS, start, place, args),
            as_git,
            "{args:?} {place:?}"
        );
        if matches!(place, Place::Empty | Place::Ignored) {
            assert_eq!(as_git.0, Some(0), "{args:?} {place:?}");
        }
    }
}

#[test]
fn a_directory_without_a_file_of_the_user_gives_way() {
    both(&["merge", "side"], &["merge", "--abort"]);
    both(&["merge", "side"], &["reset", "-q", "--merge"]);
    both(&["cherry-pick", "side"], &["cherry-pick", "--abort"]);
    both(&["cherry-pick", "side"], &["cherry-pick", "--skip"]);
}
