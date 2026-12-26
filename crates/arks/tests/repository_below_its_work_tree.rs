//! End-to-end CLI tests: the git directory is `.git` in a directory below the top of the work
//! tree (`core.worktree`). The files beside it belong to the work tree; it is no repository of
//! its own there. What is expected comes from runs of git, which each case repeats where git is
//! installed.
//!
//! Primary: <https://git-scm.com/docs/git-config> (core.worktree),
//! <https://git-scm.com/docs/git-clean>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, vars: &[(&str, &str)], args: &[&str]) -> Output {
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("XDG_CONFIG_HOME", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("LC_ALL", "C")
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

/// What a command that has to succeed prints.
fn ok(program: &str, dir: &Path, vars: &[(&str, &str)], args: &[&str]) -> String {
    let out = run(program, dir, vars, args);
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output().is_ok();
    [Some(ARKS), git.then_some("git")]
        .into_iter()
        .flatten()
        .collect()
}

/// The work tree `t` with the commit of `f1`, and untracked files above and beside the git
/// directory, which `init` makes for `t/repo` with `options`.
fn below(root: &Path, options: &[&str]) {
    let work = root.join("t");
    let repo = work.join("repo");
    fs::create_dir_all(repo.join("sub")).unwrap();
    fs::write(work.join("f1"), "x\n").unwrap();
    ok(ARKS, &repo, &[], &[&["init", "-q"], options].concat());
    let top = work.to_str().unwrap().replace('\\', "/");
    ok(ARKS, &repo, &[], &["config", "core.worktree", &top]);
    ok(ARKS, &repo, &[], &["add", "../f1"]);
    ok(ARKS, &repo, &[], &["commit", "-qm", "one"]);
    for name in ["f4", "repo/f2", "repo/sub/f3"] {
        fs::write(work.join(name), "x\n").unwrap();
    }
}

fn staged(work: &Path) -> String {
    let args = [
        "--git-dir=repo/.git",
        "--work-tree=.",
        "ls-files",
        "--stage",
    ];
    let list = ok(ARKS, work, &[], &args);
    let one = |line: &str| {
        let (entry, path) = line.split_once('\t').unwrap();
        format!("{} {path}\n", entry.split(' ').next().unwrap())
    };
    list.lines().map(one).collect()
}

const FILES: &str = "100644 f1\n100644 f4\n100644 repo/f2\n100644 repo/sub/f3\n";

#[test]
fn files_beside_the_git_directory_in_use_belong_to_the_work_tree() {
    for program in programs() {
        for (args, printed, index) in [
            (&["add", "-A"][..], "", FILES),
            (&["ls-files", "-o"], "f2\nsub/f3\n", "100644 f1\n"),
            (
                &["status", "--porcelain", "-uall"],
                "?? f4\n?? repo/f2\n?? repo/sub/f3\n",
                "100644 f1\n",
            ),
        ] {
            let tmp = TempDir::new().unwrap();
            below(tmp.path(), &[]);
            let work = tmp.path().join("t");
            let out = ok(program, &work.join("repo"), &[], args);
            assert_eq!(out, printed, "{program} {args:?}");
            assert_eq!(staged(&work), index, "{program} {args:?}");
        }
    }
}

/// The files are in the stash. They stay in the work tree as well, since git takes them out as
/// `clean -d` does; with an ignored file beside them they go one by one.
#[test]
fn stash_takes_the_files_beside_the_git_directory_in_use() {
    for program in programs() {
        for ignored in [false, true] {
            let tmp = TempDir::new().unwrap();
            below(tmp.path(), &[]);
            let repo = tmp.path().join("t/repo");
            if ignored {
                fs::create_dir_all(repo.join(".git/info")).unwrap();
                fs::write(repo.join(".git/info/exclude"), "mine\n").unwrap();
                fs::write(repo.join("mine"), "x\n").unwrap();
            }
            ok(program, &repo, &[], &["stash", "-q", "-u"]);
            assert!(!repo.join("../f4").exists(), "{program}");
            assert_eq!(repo.join("f2").exists(), !ignored, "{program}");
            assert_eq!(repo.join("sub/f3").exists(), !ignored, "{program}");
            let args = ["ls-tree", "-r", "--name-only", "--full-tree", "stash^3"];
            assert_eq!(ok(ARKS, &repo, &[], &args), "f4\nrepo/f2\nrepo/sub/f3\n");
        }
    }
}

/// `-f` skips the directory and says so. With `-ff` a file that a rule protects keeps the
/// directory, and with it `.git`; the rest goes one by one.
#[test]
fn clean_keeps_the_git_directory_in_use() {
    let options = ["--git-dir=repo/.git", "--work-tree=."];
    for program in programs() {
        for (args, printed, gone) in [
            (
                ["clean", "-fd"],
                "Removing f4\nSkipping repository repo/\n",
                false,
            ),
            (
                ["clean", "-ffd"],
                "Removing f4\nRemoving repo/f2\nRemoving repo/sub/\n",
                true,
            ),
        ] {
            let tmp = TempDir::new().unwrap();
            below(tmp.path(), &[]);
            let work = tmp.path().join("t");
            if gone {
                fs::write(work.join("repo/mine"), "x\n").unwrap();
                fs::create_dir_all(work.join("repo/.git/info")).unwrap();
                fs::write(work.join("repo/.git/info/exclude"), "mine\n").unwrap();
            }
            let out = ok(program, &work, &[], &[&options[..], &args].concat());
            assert_eq!(out, printed, "{program} {args:?}");
            assert_eq!(work.join("repo/f2").exists(), !gone, "{program} {args:?}");
            assert_eq!(staged(&work), "100644 f1\n", "{program} {args:?}");
        }
    }
}

/// A `.git` file that names the git directory in use makes a repository of its directory, and
/// so does a `.git` that is another one.
#[test]
fn other_repositories_stay_repositories() {
    for program in programs() {
        let tmp = TempDir::new().unwrap();
        below(tmp.path(), &["--separate-git-dir", "../../store"]);
        let work = tmp.path().join("t");
        let other = work.join("other");
        fs::create_dir(&other).unwrap();
        ok(ARKS, &other, &[], &["init", "-q"]);
        ok(
            ARKS,
            &other,
            &[],
            &["commit", "-q", "--allow-empty", "-m", "own"],
        );
        ok(program, &work.join("repo"), &[], &["add", "-A"]);
        let index = "100644 f1\n100644 f4\n160000 other\n160000 repo\n";
        assert_eq!(staged(&work), index, "{program}");
    }
}
