//! What `checkout`, `merge`, `cherry-pick` and `rebase` do with things in the work tree and marks
//! in the index that are not part of the commits: git-checkout(1), "overwrite-ignore";
//! git-merge(1), "PRE-MERGE CHECKS"; git-update-index(1), "Using assume-unchanged bit",
//! "Skip-worktree bit". Each case runs with git and with arks and has to end the same.

use std::fs;
use std::path::Path;
use std::process::Command;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const COMMANDS: [&[&str]; 4] = [
    &["checkout", "-q", "up"],
    &["merge", "-q", "--no-edit", "up"],
    &["cherry-pick", "up"],
    &["rebase", "-q", "up"],
];

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(program)
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join(".git/none"))
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, out) = run("git", dir, args);
    assert_eq!(code, Some(0), "{args:?}");
    out
}

fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// `up` replaces the directory `p` by a file and adds `n/new`; `main` has a commit of its own.
fn history(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main", "."]);
    git(dir, &["config", "maintenance.auto", "false"]);
    for file in ["keep", "p/x"] {
        write(dir, file, "base\n");
        git(dir, &["add", file]);
    }
    git(dir, &["commit", "-qm", "base"]);
    git(dir, &["checkout", "-q", "-b", "up"]);
    git(dir, &["rm", "-q", "p/x"]);
    write(dir, "p", "file\n");
    write(dir, "n/new", "new\n");
    git(dir, &["add", "p", "n/new"]);
    git(dir, &["commit", "-qm", "up"]);
    git(dir, &["checkout", "-q", "main"]);
    write(dir, "own", "own\n");
    git(dir, &["add", "own"]);
    git(dir, &["commit", "-qm", "own"]);
}

fn files(root: &Path, dir: &Path, all: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(root).unwrap().display().to_string();
        if name == ".git" {
            continue;
        }
        if path.is_dir() {
            all.push(format!("{name} is a directory"));
            files(root, &path, all);
        } else {
            all.push(format!("{name}: {}", fs::read_to_string(&path).unwrap()));
        }
    }
}

fn state(dir: &Path) -> String {
    let mut all = Vec::new();
    files(dir, dir, &mut all);
    all.sort();
    all.push(git(dir, &["ls-files", "-s", "-v"]));
    all.push(git(
        dir,
        &["status", "--porcelain", "--untracked-files=all"],
    ));
    all.push(git(dir, &["log", "--format=%s"]));
    all.push(git(dir, &["branch", "--format=%(HEAD) %(refname:short)"]));
    all.join("\n")
}

/// Whether each command succeeds, and that it ends as with git.
fn compare(name: &str, setup: &dyn Fn(&Path)) -> Vec<bool> {
    let ends = COMMANDS.map(|command| {
        let [theirs, ours] = ["git", ARKS].map(|program| {
            let tmp = tempfile::tempdir().unwrap();
            history(tmp.path());
            setup(tmp.path());
            let (code, _) = run(program, tmp.path(), command);
            (code, state(tmp.path()))
        });
        assert_eq!(ours, theirs, "{name}: {command:?}");
        theirs.0 == Some(0)
    });
    ends.to_vec()
}

#[test]
fn an_untracked_file_in_a_directory_that_becomes_a_file_is_kept() {
    let ends = compare("untracked", &|dir| write(dir, "p/mine", "mine\n"));
    assert_eq!(ends, [false; 4]);
}

#[test]
fn an_ignored_file_in_a_directory_that_becomes_a_file_goes() {
    let ends = compare("ignored", &|dir| {
        write(dir, ".git/info/exclude", "mine\n");
        write(dir, "p/mine", "mine\n");
    });
    assert_eq!(ends, [true; 4]);
}

#[test]
fn what_stands_in_the_place_of_a_new_directory() {
    let ends = compare("untracked", &|dir| write(dir, "n", "mine\n"));
    assert_eq!(ends, [false; 4]);
    let ends = compare("ignored", &|dir| {
        write(dir, ".git/info/exclude", "n\n");
        write(dir, "n", "mine\n");
    });
    assert_eq!(ends, [true; 4]);
}

#[test]
fn an_empty_directory_in_the_place_of_a_new_file_gives_way() {
    let ends = compare("empty", &|dir| {
        fs::create_dir_all(dir.join("n/new/deep")).unwrap();
    });
    assert_eq!(ends, [true; 4]);
}

#[test]
fn a_file_that_the_commits_do_not_change_keeps_its_mark() {
    for mark in ["--skip-worktree", "--assume-unchanged"] {
        let setup = |dir: &Path| drop(git(dir, &["update-index", mark, "keep"]));
        assert_eq!(compare(mark, &setup), [true; 4]);
    }
}

#[test]
fn nothing_is_written_while_the_index_is_locked() {
    for command in COMMANDS {
        for program in ["git", ARKS] {
            let tmp = tempfile::tempdir().unwrap();
            history(tmp.path());
            let before = state(tmp.path());
            write(tmp.path(), ".git/index.lock", "");
            assert_ne!(run(program, tmp.path(), command).0, Some(0), "{command:?}");
            fs::remove_file(tmp.path().join(".git/index.lock")).unwrap();
            assert_eq!(state(tmp.path()), before, "{program} {command:?}");
        }
    }
}
