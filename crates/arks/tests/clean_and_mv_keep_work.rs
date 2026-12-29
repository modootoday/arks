//! `clean` and `mv` delete what stock git deletes and nothing else (#1236).
//!
//! Each case is built twice with stock git, once for git and once for arks,
//! inside the test's own temporary directory; the exit code, the printed
//! lines and every remaining file are then compared. Skipped when `git` is
//! not on PATH.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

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
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Clean Tester")
        .env("GIT_AUTHOR_EMAIL", "clean@example.com")
        .env("GIT_COMMITTER_NAME", "Clean Tester")
        .env("GIT_COMMITTER_EMAIL", "clean@example.com")
        .output()
        .expect("spawn")
}

fn git(dir: &Path, args: &[&str]) {
    let out = run("git", dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn commit_all(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "files"]);
}

/// A repository with one commit at `root/rel`.
fn repository(root: &Path, rel: &str) {
    let dir = root.join(rel);
    fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main", "."]);
    write(&dir, "inner", &format!("work in {rel}\n"));
    commit_all(&dir);
}

/// Every file and directory below `root`, with file contents; the inside of
/// the outer `.git` is left out and that of nested ones is listed by name.
fn tree(root: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if rel == ".git" {
                continue;
            }
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                out.insert(format!("{rel}/"));
                if !rel.contains(".git/objects") {
                    walk(root, &path, out);
                }
            } else if meta.is_file() && !rel.contains(".git/") {
                let text = fs::read_to_string(&path).unwrap_or_default();
                let text = if rel.ends_with("/.git") { "" } else { &text };
                out.insert(format!("{rel}: {text}"));
            } else {
                out.insert(rel);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

/// The state after a command: exit code, printed lines (in any order, as the
/// order below one directory is that of the file system) and files.
#[derive(Debug, PartialEq, Eq)]
struct After {
    code: Option<i32>,
    lines: BTreeSet<String>,
    files: BTreeSet<String>,
}

fn after(program: &str, setup: &dyn Fn(&Path), sub: &str, args: &[&str]) -> After {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().join("r");
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main", "."]);
    write(&root, "a", "tracked\n");
    write(&root, "d/t", "tracked\n");
    write(&root, ".gitignore", "*.log\nbuild/\n");
    commit_all(&root);
    setup(&root);
    let out = run(program, &root.join(sub), args);
    let mut lines = BTreeSet::new();
    for stream in [&out.stdout, &out.stderr] {
        lines.extend(String::from_utf8_lossy(stream).lines().map(str::to_string));
    }
    let files = tree(&root);
    // A directory that a case has locked would outlive the temporary one.
    #[cfg(unix)]
    let _ = Command::new("chmod")
        .args(["-R", "u+rwx"])
        .arg(&root)
        .output();
    After {
        code: out.status.code(),
        lines,
        files,
    }
}

/// Run `args` in `sub` with git and with arks and compare; returns the files
/// that are left.
fn same_as_git_in(sub: &str, setup: &dyn Fn(&Path), args: &[&str]) -> BTreeSet<String> {
    let expected = after("git", setup, sub, args);
    let got = after(env!("CARGO_BIN_EXE_arks"), setup, sub, args);
    assert_eq!(
        got, expected,
        "{args:?} in '{sub}' (left: arks, right: git)"
    );
    got.files
}

fn same_as_git(setup: &dyn Fn(&Path), args: &[&str]) -> BTreeSet<String> {
    same_as_git_in("", setup, args)
}

fn has(files: &BTreeSet<String>, prefix: &str) -> bool {
    files.iter().any(|f| f.starts_with(prefix))
}

#[test]
fn clean_skips_nested_repositories() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "x/plain", "plain\n");
        repository(r, "x/sub");
        repository(r, "x/deep/er/sub");
        write(r, "x/deep/plain", "plain\n");
    };
    for args in [
        &["clean", "-fd"][..],
        &["clean", "-fdx"],
        &["clean", "-fdq"],
        &["clean", "-nd"],
        &["clean", "-ndq"],
        &["clean", "-fd", "x"],
        &["clean", "-fdx", "x"],
    ] {
        let left = same_as_git(&setup, args);
        assert!(has(&left, "x/sub/inner"), "{args:?}: {left:?}");
        assert!(has(&left, "x/sub/.git/HEAD"), "{args:?}: {left:?}");
        assert!(has(&left, "x/deep/er/sub/inner"), "{args:?}: {left:?}");
    }
    let left = same_as_git(&setup, &["clean", "-ffd"]);
    assert!(!has(&left, "x/"), "{left:?}");
}

#[test]
fn clean_skips_linked_worktrees() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        git(r, &["worktree", "add", "-q", "x/wt"]);
        write(r, "x/wt/a", "edited\n");
        write(r, "x/plain", "plain\n");
    };
    for args in [
        &["clean", "-fd"][..],
        &["clean", "-fdx"],
        &["clean", "-fd", "x"],
    ] {
        let left = same_as_git(&setup, args);
        assert!(left.contains("x/wt/a: edited\n"), "{args:?}: {left:?}");
        assert!(!has(&left, "x/plain"), "{args:?}: {left:?}");
    }
}

#[test]
fn clean_removes_directories_whose_dot_git_is_no_repository() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        fs::create_dir_all(r.join("empty/.git")).unwrap();
        write(r, "broken/.git/config", "[core]\n");
        write(r, "file/.git", "gitdir: no/such/place\n");
        write(r, "text/.git", "text\n");
    };
    let left = same_as_git(&setup, &["clean", "-fd"]);
    assert!(!has(&left, "empty/") && !has(&left, "file/"), "{left:?}");
}

#[test]
fn clean_keeps_ignored_and_excluded_files_in_untracked_directories() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, ".git/info/exclude", "secret\n");
        write(r, "new/keep.log", "ignored\n");
        write(r, "new/secret", "ignored\n");
        write(r, "new/plain", "plain\n");
        write(r, "new/sub/plain", "plain\n");
        write(r, "new/deep/er/keep.log", "ignored\n");
        write(r, "new/deep/er/plain", "plain\n");
        write(r, "notes/only.log", "ignored\n");
        write(r, "build/out", "ignored\n");
        write(r, "d/plain", "plain\n");
    };
    for args in [
        &["clean", "-fd"][..],
        &["clean", "-nd"],
        &["clean", "-fdq"],
        &["clean", "-f"],
        &["clean", "-f", "new"],
        &["clean", "-f", "new/sub"],
        &["clean", "-fd", "new/plain"],
        &["clean", "-fd", "-e", "plain"],
        &["clean", "-fdx", "-e", "plain"],
        &["clean", "-fdx", "-e", "/new/deep"],
    ] {
        let left = same_as_git(&setup, args);
        if !args.contains(&"-fdx") {
            assert!(left.contains("new/keep.log: ignored\n"), "{args:?}");
            assert!(left.contains("new/secret: ignored\n"), "{args:?}");
            assert!(left.contains("new/deep/er/keep.log: ignored\n"), "{args:?}");
            assert!(left.contains("notes/only.log: ignored\n"), "{args:?}");
        }
        if args.contains(&"-e") {
            assert!(left.contains("new/deep/er/plain: plain\n"), "{args:?}");
        }
    }
    let left = same_as_git(&setup, &["clean", "-fdx"]);
    assert!(!has(&left, "new/") && !has(&left, "build/"), "{left:?}");
}

#[test]
fn clean_with_capital_x_removes_only_ignored_files() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "new/gone.log", "ignored\n");
        write(r, "new/plain", "plain\n");
        write(r, "notes/only.log", "ignored\n");
        write(r, "build/out", "ignored\n");
        write(r, "top.log", "ignored\n");
        write(r, "top", "plain\n");
        repository(r, "build/sub");
        repository(r, "sub");
        write(r, "sub/mine.log", "theirs\n");
    };
    for args in [
        &["clean", "-fdX"][..],
        &["clean", "-ndX"],
        &["clean", "-fX"],
        &["clean", "-fX", "new", "build"],
        &["clean", "-fdX", "-e", "top"],
    ] {
        let left = same_as_git(&setup, args);
        assert!(left.contains("new/plain: plain\n"), "{args:?}: {left:?}");
        assert!(has(&left, "build/sub/inner"), "{args:?}: {left:?}");
        assert!(has(&left, "sub/mine.log"), "{args:?}: {left:?}");
    }
}

#[test]
fn clean_refuses_both_kinds_of_ignored_files() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| write(r, "new/plain", "plain\n");
    let args = ["clean", "-fdxX"];
    let expected = after("git", &setup, "", &args);
    let got = after(env!("CARGO_BIN_EXE_arks"), &setup, "", &args);
    // The wording changed between git releases.
    assert_eq!((got.code, got.files), (expected.code, expected.files));
}

#[test]
fn clean_leaves_submodules_and_replaced_files_alone() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        repository(r, "mod");
        git(r, &["add", "mod"]);
        git(r, &["commit", "-q", "-m", "submodule"]);
        write(r, "mod/untracked", "theirs\n");
        fs::remove_file(r.join("a")).unwrap();
        write(r, "a/new", "in the place of a tracked file\n");
    };
    for args in [
        &["clean", "-fd"][..],
        &["clean", "-ffdx"],
        &["clean", "-fdX"],
        &["clean", "-fd", "mod"],
    ] {
        let left = same_as_git(&setup, args);
        assert!(left.contains("mod/untracked: theirs\n"), "{args:?}");
        assert!(has(&left, "a/new"), "{args:?}: {left:?}");
    }
}

/// A repository in the place of a tracked file stays with its commits and its other files,
/// without `-ff` and with it.
#[test]
fn clean_leaves_a_repository_in_the_place_of_a_file() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        fs::remove_file(r.join("a")).unwrap();
        repository(r, "a");
        write(r, "a/untracked", "theirs\n");
    };
    for args in [
        &["clean", "-fd"][..],
        &["clean", "-fdx"],
        &["clean", "-fd", "a"],
        &["clean", "-ffd"],
        &["clean", "-ffdx"],
        &["clean", "-ff", "a"],
        &["clean", "-ffd", "a/untracked"],
    ] {
        let left = same_as_git(&setup, args);
        assert!(left.contains("a/untracked: theirs\n"), "{args:?}");
        assert!(left.contains("a/.git/HEAD"), "{args:?}");
    }
}

#[test]
fn clean_keeps_the_current_directory() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "new/plain", "plain\n");
        write(r, "new/sub/plain", "plain\n");
    };
    for (sub, args) in [
        ("new", &["clean", "-fd"][..]),
        ("new/sub", &["clean", "-fd", ".."]),
        ("new/sub", &["clean", "-nd", ".."]),
        ("d", &["clean", "-fd", "../new"]),
    ] {
        let left = same_as_git_in(sub, &setup, args);
        assert!(left.contains("d/t: tracked\n"), "{args:?}: {left:?}");
        assert!(sub == "d" || left.contains(&format!("{sub}/")), "{args:?}");
    }
}

#[cfg(unix)]
#[test]
fn clean_does_not_follow_or_remove_a_link_named_as_a_directory() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "new/plain", "plain\n");
        std::os::unix::fs::symlink("new", r.join("link")).unwrap();
    };
    let left = same_as_git(&setup, &["clean", "-f", "link/"]);
    assert!(left.contains("link") && has(&left, "new/plain"), "{left:?}");
    let left = same_as_git(&setup, &["clean", "-f", "link"]);
    assert!(
        !left.contains("link") && has(&left, "new/plain"),
        "{left:?}"
    );
}

#[test]
fn mv_refuses_two_sources_for_one_target() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "p/k", "p\n");
        write(r, "q/k", "q\n");
        write(r, "dst/other", "o\n");
        commit_all(r);
        write(r, "p/k", "p edited\n");
        write(r, "q/k", "q edited\n");
    };
    for args in [
        &["mv", "p/k", "q/k", "dst"][..],
        &["mv", "-f", "p/k", "q/k", "dst"],
        &["mv", "p/k", "p/k", "dst"],
        &["mv", "-k", "p/k", "q/k", "dst"],
    ] {
        let left = same_as_git(&setup, args);
        assert!(left.contains("q/k: q edited\n"), "{args:?}: {left:?}");
        let target = if args[1] == "-k" { "dst/k" } else { "p/k" };
        assert!(left.contains(&format!("{target}: p edited\n")), "{args:?}");
    }
}

/// A link that leads nowhere is in the way like every other file (#1457).
#[cfg(unix)]
#[test]
fn mv_does_not_replace_a_link_that_leads_nowhere() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "m", "m\n");
        write(r, "n", "n\n");
        write(r, "s/f", "s\n");
        write(r, "dst/other", "o\n");
        commit_all(r);
        for link in ["l", "dst/m"] {
            std::os::unix::fs::symlink("none", r.join(link)).unwrap();
        }
    };
    for (args, link, stays) in [
        (&["mv", "m", "l"][..], "l", true),
        (&["mv", "-k", "m", "l"], "l", true),
        (&["mv", "s", "l"], "l", true),
        (&["mv", "-f", "s", "l"], "l", true),
        (&["mv", "m", "dst"], "dst/m", true),
        (&["mv", "m", "n", "dst"], "dst/m", true),
        (&["mv", "-k", "m", "n", "dst"], "dst/m", true),
        (&["mv", "-f", "m", "l"], "l", false),
        (&["mv", "-f", "m", "dst"], "dst/m", false),
    ] {
        let left = same_as_git(&setup, args);
        assert_eq!(left.contains(link), stays, "{args:?}: {left:?}");
    }
}

/// The files of two directories count one by one, and a target that exists
/// already is overwritten with `-f`, by the second source as well.
#[test]
fn mv_compares_the_targets_that_git_compares() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "p/k", "p\n");
        write(r, "q/k", "q\n");
        write(r, "p/s/x", "p\n");
        write(r, "q/s/x", "q\n");
        write(r, "r/s/y", "r\n");
        write(r, "dst/k", "old\n");
        commit_all(r);
    };
    for args in [
        &["mv", "-f", "p/k", "q/k", "dst"][..],
        &["mv", "p/s", "q/s", "dst"],
        &["mv", "-f", "p/s", "q/s", "dst"],
        &["mv", "p/s", "p/s", "dst"],
    ] {
        same_as_git(&setup, args);
    }
    // Git moves the first directory and then fails. Not yet as Git: the exit
    // code and the text of that failure.
    let args = ["mv", "p/s", "r/s", "dst"];
    let git = after("git", &setup, "", &args);
    let got = after(env!("CARGO_BIN_EXE_arks"), &setup, "", &args);
    assert_ne!(got.code, Some(0), "{got:?}");
    assert_eq!(got.files, git.files);
}

/// What `:!` names stays.
#[test]
fn clean_leaves_out_what_an_exclusion_names() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "keep", "plain\n");
        write(r, "other", "plain\n");
    };
    for spec in [":!keep", ":(exclude)keep", ":^keep"] {
        let left = same_as_git(&setup, &["clean", "-f", ".", spec]);
        assert!(left.contains("keep: plain\n"), "{spec}: {left:?}");
        assert!(!left.contains("other: plain\n"), "{spec}: {left:?}");
    }
}

#[test]
fn clean_keeps_a_directory_that_another_pathspec_points_into() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        fs::create_dir_all(r.join("new/empty")).unwrap();
        write(r, "new/plain", "plain\n");
        repository(r, "sub");
        write(r, "sub/plain", "theirs\n");
    };
    for args in [
        &["clean", "-f", "new", "new/empty"][..],
        &["clean", "-f", "new/empty", "new"],
        &["clean", "-f", "new", "new/missing"],
        &["clean", "-ff", "sub", "sub/plain"],
        &["clean", "-ff", "sub", "sub/plain/"],
        &["clean", "-ff", "sub", "sub/missing/"],
    ] {
        let left = same_as_git(&setup, args);
        assert!(has(&left, "new/"), "{args:?}: {left:?}");
        assert!(left.contains("sub/plain: theirs\n"), "{args:?}: {left:?}");
    }
    // Named with a slash, the directory itself is meant.
    let left = same_as_git(&setup, &["clean", "-ff", "new/", "new/empty"]);
    assert!(!has(&left, "new/"), "{left:?}");
    let ignored = |r: &Path| {
        repository(r, "new/sub.log");
        write(r, "new/plain", "plain\n");
        fs::create_dir_all(r.join("new/empty.log")).unwrap();
    };
    for args in [
        &["clean", "-ff", "new/sub.log/inner", "new/"][..],
        &["clean", "-ff", "new/empty.log/missing", "new/"],
        &["clean", "-ff", "new/"],
    ] {
        let left = same_as_git(&ignored, args);
        assert!(has(&left, "new/sub.log/inner"), "{args:?}: {left:?}");
        assert!(left.contains("new/empty.log/"), "{args:?}: {left:?}");
    }
    let left = same_as_git(&setup, &["clean", "-f", "sub/", "sub/missing"]);
    assert!(left.contains("sub/plain: theirs\n"), "{left:?}");
}

#[test]
fn clean_refuses_an_empty_pathspec() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "new/plain", "plain\n");
        write(r, "top", "plain\n");
    };
    for args in [
        &["clean", "-fd", ""][..],
        &["clean", "-fd", "new", ""],
        &["clean", "-nd", ""],
    ] {
        let left = same_as_git(&setup, args);
        assert!(has(&left, "new/plain") && has(&left, "top"), "{args:?}");
    }
}

#[test]
fn clean_takes_exclude_patterns_literally() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "new/#name", "plain\n");
        write(r, "new/plain", "plain\n");
    };
    let left = same_as_git(&setup, &["clean", "-fd", "-e", "#name"]);
    assert!(has(&left, "new/#name"), "{left:?}");
}

#[cfg(unix)]
#[test]
fn clean_reads_trailing_blanks_of_exclude_patterns() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "new/k", "without a blank\n");
        write(r, "new/k ", "with a blank\n");
    };
    for args in [
        &["clean", "-fd", "-e", "k "][..],
        &["clean", "-fd", "-e", "k\\ "],
        &["clean", "-fdX", "-e", "k "],
    ] {
        same_as_git(&setup, args);
    }
}

#[cfg(unix)]
#[test]
fn clean_skips_a_repository_whose_head_is_a_symbolic_link() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        repository(r, "new/sub");
        let sub = r.join("new/sub");
        git(&sub, &["pack-refs", "--all"]);
        fs::remove_file(sub.join(".git/HEAD")).unwrap();
        std::os::unix::fs::symlink("refs/heads/main", sub.join(".git/HEAD")).unwrap();
    };
    let left = same_as_git(&setup, &["clean", "-fd"]);
    assert!(has(&left, "new/sub/inner"), "{left:?}");
}

#[test]
fn clean_refuses_a_path_that_leaves_the_repository_and_comes_back() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        write(r, "new/plain", "plain\n");
        write(r, "d/plain", "plain\n");
    };
    for (sub, args) in [
        ("", &["clean", "-fd", "../r"][..]),
        ("", &["clean", "-fd", "new", "../r/d"]),
        ("d", &["clean", "-fd", "../../r"]),
    ] {
        // The message holds the path of the temporary directory.
        let expected = after("git", &setup, sub, args);
        let got = after(env!("CARGO_BIN_EXE_arks"), &setup, sub, args);
        assert_eq!(expected.code, Some(128), "{args:?}: {expected:?}");
        assert_eq!((got.code, &got.files), (expected.code, &expected.files));
    }
    let left = same_as_git_in("d", &setup, &["clean", "-fd", "../new/../new"]);
    assert!(!has(&left, "new/") && has(&left, "d/plain"), "{left:?}");
}

/// A directory whose `.git` has an invalid `HEAD` or no `refs` is a plain
/// directory, for `-f` and for `-ff`.
#[test]
fn clean_counts_as_a_repository_what_git_counts() {
    if !git_available() {
        return;
    }
    let setup = |r: &Path| {
        for name in ["new/head", "new/refs", "new/none", "log/head"] {
            repository(r, name);
        }
        for name in ["new/head", "log/head"] {
            fs::write(r.join(name).join(".git/HEAD"), "garbage\n").unwrap();
        }
        fs::remove_dir_all(r.join("new/refs/.git/refs")).unwrap();
        fs::remove_file(r.join("new/none/.git/HEAD")).unwrap();
        write(r, "log/head/keep.log", "ignored\n");
        write(r, "file/space/.git", "gitdir:../../new/good/.git\n");
        repository(r, "new/good");
        write(r, "file/named/.git", "gitdir: ../../new/good/.git\r\n");
    };
    for args in [
        &["clean", "-fd"][..],
        &["clean", "-fdx"],
        &["clean", "-nd"],
        &["clean", "-ffd"],
        &["clean", "-ffdx"],
        &["clean", "-f", "new/head"],
    ] {
        let left = same_as_git(&setup, args);
        if !args.contains(&"-ffdx") && !args.contains(&"-fdx") {
            assert!(left.contains("log/head/keep.log: ignored\n"), "{args:?}");
        }
    }
}

#[cfg(unix)]
#[test]
fn clean_applies_the_limits_of_git_to_a_dot_git() {
    use std::os::unix::fs::PermissionsExt;
    if !git_available() {
        return;
    }
    let link = |r: &Path| {
        repository(r, "new/link");
        let head = r.join("new/link/.git/HEAD");
        fs::remove_file(&head).unwrap();
        std::os::unix::fs::symlink("refs", head).unwrap();
        write(r, "new/link/keep.log", "ignored\n");
    };
    let large = |r: &Path| {
        repository(r, "good");
        let blank = "\n".repeat(1 << 20);
        write(
            r,
            "new/large/.git",
            &format!("gitdir: ../../good/.git{blank}"),
        );
        write(r, "new/large/keep.log", "ignored\n");
    };
    let locked = |r: &Path| {
        repository(r, "new/locked");
        write(r, "new/locked/keep.log", "ignored\n");
        let objects = r.join("new/locked/.git/objects");
        fs::set_permissions(objects, fs::Permissions::from_mode(0o000)).unwrap();
    };
    for args in [&["clean", "-ffd"][..], &["clean", "-fd"], &["clean", "-nd"]] {
        for setup in [&link as &dyn Fn(&Path), &large, &locked] {
            let left = same_as_git(setup, args);
            assert!(
                left.iter().any(|f| f.ends_with("keep.log: ignored\n")),
                "{args:?}"
            );
        }
    }
}

/// What cannot be deleted is named, and the exit code tells it.
#[cfg(unix)]
#[test]
fn clean_reports_what_it_could_not_delete() {
    use std::os::unix::fs::PermissionsExt;
    if !git_available() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q", "-b", "main", "."]);
    write(root, "new/locked/plain", "plain\n");
    write(root, "new/plain", "plain\n");
    let mode = |m| fs::set_permissions(root.join("new/locked"), fs::Permissions::from_mode(m));
    mode(0o555).unwrap();
    if fs::write(root.join("new/locked/probe"), "x").is_ok() {
        // Running as root: modes do not stop a deletion.
        return;
    }
    let out = run(env!("CARGO_BIN_EXE_arks"), root, &["clean", "-fd"]);
    mode(0o755).unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("failed to remove new/locked/plain: Permission denied"),
        "{err}"
    );
    assert!(root.join("new/locked/plain").exists());
    assert!(!root.join("new/plain").exists());
}

/// Rename by way of a third name: some disks take the two names for one.
fn rename(root: &Path, from: &str, to: &str) {
    fs::rename(root.join(from), root.join("between")).unwrap();
    fs::rename(root.join("between"), root.join(to)).unwrap();
}

/// `init` sets `core.ignoreCase` on Windows and macOS. A tracked file whose name has another case
/// on the disk is no untracked file then.
#[test]
fn clean_keeps_a_tracked_file_whose_name_has_another_case() {
    if !git_available() {
        return;
    }
    let setup = |root: &Path| {
        git(root, &["config", "core.ignoreCase", "true"]);
        rename(root, "a", "A");
        rename(root, "d", "D");
        write(root, "A", "edited\n");
        write(root, "D/t", "edited\n");
        write(root, "D/new", "new\n");
        write(root, "D/s/new", "new\n");
        write(root, "D/x.log", "ignored\n");
    };
    for args in [
        &["clean", "-n"][..],
        &["clean", "-nd"],
        &["clean", "-f"],
        &["clean", "-fd"],
        &["clean", "-fdx"],
        &["clean", "-fdX"],
        &["clean", "-ffdx"],
        &["clean", "-fd", "D"],
        &["clean", "-f", "A"],
    ] {
        let left = same_as_git_in("", &setup, args);
        for file in ["A: edited\n", "D/t: edited\n"] {
            assert!(left.contains(file), "{file:?} after {args:?}: {left:?}");
        }
    }
}

#[test]
fn clean_keeps_a_submodule_whose_name_has_another_case() {
    if !git_available() {
        return;
    }
    let setup = |root: &Path| {
        repository(root, "sub");
        git(root, &["add", "sub"]);
        git(root, &["commit", "-q", "-m", "submodule"]);
        git(root, &["config", "core.ignoreCase", "true"]);
        rename(root, "sub", "Sub");
        write(root, "Sub/new", "new\n");
    };
    for args in [
        &["clean", "-fd"][..],
        &["clean", "-ffd"],
        &["clean", "-ffdx"],
    ] {
        let left = same_as_git_in("", &setup, args);
        assert!(left.contains("Sub/new: new\n"), "{args:?}: {left:?}");
    }
}

/// Without the setting, two names that differ in case are two files, on a disk that has both.
#[test]
#[cfg(target_os = "linux")]
fn clean_tells_the_cases_apart_without_the_setting() {
    if !git_available() {
        return;
    }
    let setup = |root: &Path| {
        git(root, &["config", "core.ignoreCase", "false"]);
        write(root, "A", "new\n");
        write(root, "D/new", "new\n");
    };
    let left = same_as_git_in("", &setup, &["clean", "-fd"]);
    assert!(
        !left.contains("A: new\n") && left.contains("a: tracked\n"),
        "{left:?}"
    );
}

/// A file or directory of the other kind has not the name of the tracked one in another case.
#[test]
#[cfg(target_os = "linux")]
fn clean_removes_the_other_kind_under_a_name_in_another_case() {
    if !git_available() {
        return;
    }
    let setup = |root: &Path| {
        git(root, &["config", "core.ignoreCase", "true"]);
        write(root, "A/new", "new\n");
        write(root, "D", "new\n");
    };
    let left = same_as_git_in("", &setup, &["clean", "-fd"]);
    assert!(
        !left.contains("A/") && !left.contains("D: new\n"),
        "{left:?}"
    );
}
