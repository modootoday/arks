//! An untracked repository in the work tree is one path; no command goes into it (#1455).
//!
//! Each case is built twice with stock git, once for git and once for arks, inside the
//! test's own temporary directory. The status, the output, the index, the files that are
//! left and the stash are then compared. Skipped when `git` is not on PATH.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `program` (git or arks) in `dir`, away from the user's configuration.
fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(dir);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("XDG_CONFIG_HOME", dir.join("no-such-dir"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git");
    for who in ["AUTHOR", "COMMITTER"] {
        cmd.env(format!("GIT_{who}_NAME"), "t")
            .env(format!("GIT_{who}_EMAIL"), "t@example.com")
            .env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    cmd.output().expect("spawn")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    // Older than every index, so that no command has to read an unchanged file again.
    let past = SystemTime::now() - Duration::from_secs(60);
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(past).unwrap();
}

fn repository(dir: &Path, with_commit: bool) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main", "."]);
    if with_commit {
        write(dir, "in", "in\n");
        git(dir, &["add", "in"]);
        git(dir, &["commit", "-q", "-m", "in"]);
    }
    write(dir, "own", "word\n");
    write(dir, "deep/f", "word\n");
}

/// The places and kinds of the repository.
const LAYOUTS: &[&str] = &[
    "commit",
    "no commit",
    "worktree",
    "below untracked",
    "below tracked",
    "ignored",
    "tracked inside",
    "not a repository",
    "damaged HEAD",
    "gitdir of nothing",
    "bare",
    #[cfg(unix)]
    "link to a repository",
];

fn prepare(root: &Path, layout: &str) {
    git(root, &["init", "-q", "-b", "main", "."]);
    write(root, "a", "1\n");
    write(root, "t/f", "1\n");
    git(root, &["add", "a", "t"]);
    git(root, &["commit", "-q", "-m", "1"]);
    write(root, "a", "two\n");
    write(root, "z", "word\n");
    match layout {
        "commit" => repository(&root.join("n"), true),
        "no commit" => repository(&root.join("n"), false),
        "worktree" => {
            git(root, &["worktree", "add", "-q", "--detach", "n"]);
            write(root, "n/own", "word\n");
        }
        "below untracked" => {
            write(root, "u/f", "word\n");
            repository(&root.join("u/n"), true);
        }
        "below tracked" => repository(&root.join("t/n"), true),
        "ignored" => {
            write(root, ".gitignore", "n\n");
            repository(&root.join("n"), true);
        }
        "tracked inside" => {
            write(root, "n/t", "1\n");
            git(root, &["add", "n/t"]);
            git(root, &["commit", "-q", "-m", "t"]);
            repository(&root.join("n"), true);
        }
        "not a repository" => {
            write(root, "n/own", "word\n");
            write(root, "n/.git/HEAD", "word\n");
        }
        "damaged HEAD" => {
            repository(&root.join("n"), true);
            write(root, "n/.git/HEAD", "word\n");
        }
        "gitdir of nothing" => {
            write(root, "n/own", "word\n");
            write(root, "n/.git", "gitdir: none\n");
        }
        "bare" => {
            git(root, &["init", "-q", "--bare", "n"]);
            fs::create_dir_all(root.join("e/e")).unwrap();
        }
        #[cfg(unix)]
        "link to a repository" => {
            repository(&root.join("o"), true);
            std::os::unix::fs::symlink("o", root.join("l")).unwrap();
        }
        other => panic!("{other}"),
    }
}

fn files(dir: &Path, below: &str, out: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = format!("{below}{}", entry.file_name().to_string_lossy());
        if entry.file_name() == ".git" {
            out.push(name);
        } else if entry.path().is_dir() {
            out.push(format!("{name}/"));
            files(&entry.path(), &format!("{name}/"), out);
        } else {
            out.push(format!(
                "{name}={}",
                fs::read_to_string(entry.path()).unwrap()
            ));
        }
    }
}

/// What `program` prints and leaves. Hints are advice, with another text for each program.
fn after(program: &str, layout: &str, args: &[&str]) -> Vec<String> {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    prepare(root, layout);
    let out = run(program, root, args);
    let mut seen = vec![format!("status {:?}", out.status.code())];
    seen.extend(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(String::from),
    );
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    seen.extend(
        err.lines()
            .filter(|l| !l.starts_with("hint:") && !l.contains("unable to index file"))
            .map(|l| format!("err {l}")),
    );
    seen.push(git(root, &["ls-files", "-s"]));
    let mut left = Vec::new();
    files(root, "", &mut left);
    left.sort();
    seen.extend(left);
    let stash = run("git", root, &["ls-tree", "-r", "--name-only", "stash^3"]);
    seen.push(format!("stash {}", String::from_utf8_lossy(&stash.stdout)));
    seen
}

fn same_as_git(commands: &[&[&str]]) {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skip: no git");
        return;
    }
    let mut wrong = String::new();
    for layout in LAYOUTS {
        for args in commands {
            let want = after("git", layout, args);
            let got = after(ARKS, layout, args);
            if want != got {
                wrong += &format!("[{layout}] {args:?}\n  git  {want:?}\n  arks {got:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn listings_name_the_repository_and_not_its_files() {
    same_as_git(&[
        &["ls-files", "-o"],
        &["ls-files", "-o", "--exclude-standard"],
        &["ls-files", "-o", "--directory"],
        &["ls-files", "-o", "-i", "--exclude-standard"],
        &["ls-files", "-o", "n"],
        &["ls-files", "-o", "u"],
        &["ls-files", "-o", "l"],
        &["status", "--porcelain"],
        &["status", "--porcelain", "-uall"],
        &["status", "--porcelain", "-uall", "--ignored"],
    ]);
}

#[test]
fn grep_does_not_search_the_repository() {
    same_as_git(&[
        &["grep", "-l", "--untracked", "word"],
        &["grep", "-n", "--untracked", "[a-z1-9]"],
        &["grep", "-l", "--untracked", "--no-exclude-standard", "word"],
    ]);
}

#[test]
fn stash_leaves_the_repository_in_place() {
    same_as_git(&[
        &["stash", "-q", "-u"],
        &["stash", "-u"],
        &["stash", "-a"],
        &["stash", "push", "-q", "-u", "--", "a", "z"],
    ]);
}

#[test]
fn add_records_the_commit_or_nothing() {
    same_as_git(&[
        &["add", "."],
        &["add", "-A"],
        &["add", "-n", "."],
        &["add", "-v", "."],
        &["add", "--no-warn-embedded-repo", "."],
        &["add", "-f", "."],
        &["add", "--ignore-errors", "."],
        &["add", "-u"],
        &["add", "t"],
        &["commit", "-q", "-a", "-m", "all"],
    ]);
}

/// `-N` needs no commit in the repository.
#[test]
fn add_with_intent_records_a_repository_without_a_commit() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for spec in [".", "n", "n/"] {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        prepare(root, "no commit");
        let out = run(ARKS, root, &["add", "-N", spec]);
        assert_eq!(out.status.code(), Some(0), "{spec}");
        let said = String::from_utf8(out.stderr).unwrap();
        let first = said.lines().next();
        assert_eq!(first, Some("warning: adding embedded git repository: n"));
        assert_eq!(
            git(root, &["ls-files", "-s", "n"]),
            "160000 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\tn\n"
        );
    }
}

/// The other layouts, and that one with a git that behaves so.
#[test]
fn add_with_intent_records_the_repository() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for layout in LAYOUTS {
        for args in [&["add", "-N", "."][..], &["add", "-N", "-v", "."]] {
            let want = after("git", layout, args);
            if *layout == "no commit" && want[0] != "status Some(0)" {
                continue;
            }
            assert_eq!(
                after(ARKS, layout, args),
                want,
                "[{layout}] {args:?} (left: arks)"
            );
        }
    }
}

/// What `-N` has put into the index is staged by a later `add`, which needs a commit then.
/// `-N` itself leaves a repository that the index has.
#[test]
fn add_after_intent_takes_the_commit() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let of = |program: &str, layout: &str, tracked: bool, args: &[&str]| {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        prepare(root, layout);
        if tracked {
            // The index has the commit before the present one.
            git(root, &["add", "n"]);
            git(root, &["commit", "-q", "-m", "n"]);
            git(
                &root.join("n"),
                &["commit", "-q", "-a", "--allow-empty", "-m", "2"],
            );
        } else {
            // Stock git before 2.56 has no such entry without a commit, so arks makes it.
            let out = run(ARKS, root, &["add", "-N", "n"]);
            assert_eq!(out.status.code(), Some(0));
        }
        let out = run(program, root, args);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        let err: Vec<String> = err
            .lines()
            .filter(|l| !l.starts_with("hint:") && !l.contains("unable to index file"))
            .map(String::from)
            .collect();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            err,
            git(root, &["ls-files", "-s"]),
            git(root, &["diff", "--cached", "--name-only"]),
        )
    };
    for (layout, tracked, args) in [
        ("commit", false, &["add", "n"][..]),
        ("commit", false, &["add", "."]),
        ("commit", false, &["add", "-u"]),
        ("no commit", false, &["add", "n"]),
        ("no commit", false, &["add", "."]),
        ("no commit", false, &["add", "-v", "."]),
        ("no commit", false, &["add", "-n", "."]),
        ("no commit", false, &["add", "-u"]),
        ("no commit", false, &["add", "--ignore-errors", "."]),
        ("commit", true, &["add", "-N", "."]),
        ("commit", true, &["add", "-N", "n"]),
        ("commit", true, &["add", "n"]),
    ] {
        assert_eq!(
            of(ARKS, layout, tracked, args),
            of("git", layout, tracked, args),
            "[{layout}, tracked {tracked}] {args:?} (left: arks)"
        );
    }
}

/// Naming the repository or a file in it. The layouts without `n` have no such path.
#[test]
fn add_of_the_repository_by_name() {
    same_as_git(&[
        &["add", "n"],
        &["add", "l"],
        &["add", "-N", "l"],
        &["add", "n/"],
        &["add", "n/own"],
        &["add", "-f", "n"],
        &["add", "-f", "n/own"],
        &["add", "n/none"],
        &["add", "-A", "n"],
        &["add", "n/deep"],
        &["add", "u/n"],
        &["add", "t/n"],
    ]);
}

/// The repository alone is a reason to make a stash, and it is still there after a `pop`.
/// `pop` runs only where there is a stash.
#[test]
fn stash_with_nothing_but_the_repository() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let of = |program: &str, args: &[&str]| {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        prepare(root, "commit");
        write(root, "a", "1\n");
        fs::remove_file(root.join("z")).unwrap();
        let saved = run(program, root, args);
        let parents = run("git", root, &["log", "-1", "--format=%P", "stash"]);
        let popped = parents
            .status
            .success()
            .then(|| run(program, root, &["stash", "pop", "-q"]).status.code());
        let mut left = Vec::new();
        files(root, "", &mut left);
        left.sort();
        (
            (saved.status.code(), saved.stdout, saved.stderr),
            String::from_utf8_lossy(&parents.stdout)
                .split_whitespace()
                .count(),
            popped,
            left,
        )
    };
    for args in [
        &["stash", "-u"][..],
        &["stash", "-q", "-a"],
        &["stash", "push", "-u", "--", "a"],
    ] {
        assert_eq!(of("git", args), of(ARKS, args), "{args:?}");
    }
}
