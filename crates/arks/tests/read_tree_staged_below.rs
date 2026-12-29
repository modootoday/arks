//! `read-tree -m -u` with two trees, where a file comes to the place of a directory in which only
//! the index knows of a file. The edit of such a file stays; an unchanged one leaves the index.
//!
//! Cite: <https://git-scm.com/docs/git-read-tree> (`-m`, `-u`, `-n`, "Two Tree Merge").

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `main` has `o` and `p/x`. `file` has the file `p` in the place of the directory.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let top = dir.path();
    git(top, &["init", "-q", "-b", "main"]);
    put(top, "o", "o\n");
    put(top, "p/x", "x\n");
    git(top, &["add", "o", "p/x"]);
    git(top, &["commit", "-qm", "main"]);
    git(top, &["checkout", "-qb", "file"]);
    git(top, &["rm", "-rq", "p"]);
    put(top, "p", "p\n");
    git(top, &["add", "p"]);
    git(top, &["commit", "-qm", "file"]);
    git(top, &["checkout", "-q", "main"]);
    dir
}

fn put(top: &Path, name: &str, text: &str) {
    fs::create_dir_all(top.join(name).parent().unwrap()).unwrap();
    fs::write(top.join(name), text).unwrap();
}

fn stage(top: &Path, name: &str) {
    put(top, name, "first\n");
    git(top, &["add", name]);
}

/// What is at `path` and below it: files, links and empty directories.
fn seen_at(path: &Path, name: &str, found: &mut Vec<String>) {
    let kind = fs::symlink_metadata(path).unwrap().file_type();
    if kind.is_symlink() {
        found.push(format!("{name} -> {:?}", fs::read_link(path).unwrap()));
    } else if kind.is_dir() {
        let mut names: Vec<_> = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != ".git")
            .collect();
        names.sort();
        found.push(format!("{name}/"));
        for below in names {
            seen_at(&path.join(&below), &format!("{name}/{below}"), found);
        }
    } else {
        found.push(format!("{name}: {}", fs::read_to_string(path).unwrap()));
    }
}

/// Run `read-tree` with both programs after `prepare` has changed a new repository. Exit code,
/// message, index and files have to be the same. A refused command changes nothing, and after
/// any other the index can be written as a tree.
fn read_tree(args: &[&str], prepare: &dyn Fn(&Path)) -> (Option<i32>, String) {
    let mut seen = Vec::new();
    for program in ["git", env!("CARGO_BIN_EXE_arks")] {
        let dir = repository();
        let top = dir.path();
        prepare(top);
        let state = || {
            let mut found = Vec::new();
            seen_at(top, "", &mut found);
            (git(top, &["ls-files", "-s"]), found)
        };
        let before = state();
        let mut all = vec!["read-tree"];
        all.extend(args);
        let out = run(program, top, &all);
        let after = state();
        if out.status.success() {
            git(top, &["write-tree"]);
        } else {
            assert_eq!(before, after, "{program} {all:?}");
        }
        let error = String::from_utf8(out.stderr).unwrap();
        seen.push((out.status.code(), error, after));
    }
    let ours = seen.pop().unwrap();
    assert_eq!(ours, seen[0], "read-tree {args:?}");
    (ours.0, ours.2.0)
}

const MERGE: &[&str] = &["-m", "-u", "HEAD", "file"];
const DRY_RUN: &[&str] = &["-n", "-m", "-u", "HEAD", "file"];

fn stays(prepare: &dyn Fn(&Path)) {
    for args in [MERGE, DRY_RUN] {
        assert_eq!(read_tree(args, prepare).0, Some(128), "{args:?}");
    }
}

/// The file `name` leaves the index and the work tree.
fn goes(name: &str, prepare: &dyn Fn(&Path)) {
    let (code, index) = read_tree(MERGE, prepare);
    assert_eq!(code, Some(0));
    assert!(!index.contains(name), "{index}");
    assert_eq!(read_tree(DRY_RUN, prepare).0, Some(0));
}

#[test]
fn an_edit_after_add_stays() {
    for name in ["p/y", "p/q/y"] {
        stays(&|top| {
            stage(top, name);
            put(top, name, "second\n");
        });
        // The size is the same.
        stays(&|top| {
            stage(top, name);
            put(top, name, "FIRST\n");
        });
    }
}

#[test]
fn a_file_added_with_intent_stays() {
    for text in ["mine\n", ""] {
        stays(&|top| {
            put(top, "p/y", text);
            git(top, &["add", "-N", "p/y"]);
        });
    }
}

#[test]
fn an_unchanged_file_leaves_the_index() {
    for name in ["p/y", "p/q/y"] {
        goes(name, &|top| stage(top, name));
        goes(name, &|top| {
            stage(top, name);
            fs::remove_file(top.join(name)).unwrap();
        });
    }
    goes("p/y", &|top| {
        put(top, "p/y", "mine\n");
        git(top, &["add", "-N", "p/y"]);
        fs::remove_file(top.join("p/y")).unwrap();
    });
}

#[test]
fn a_staged_file_in_the_place_of_a_directory() {
    let staged = |top: &Path| {
        git(top, &["checkout", "-q", "file"]);
        git(top, &["rm", "-q", "p"]);
        git(top, &["commit", "-qm", "none"]);
        // `init` sets it on Windows and macOS, where git lets the staged file give way.
        git(top, &["config", "core.ignoreCase", "false"]);
        stage(top, "p");
    };
    let args = &["-m", "-u", "HEAD", "main"];
    assert_eq!(read_tree(args, &staged).0, Some(128));
    let missing = |top: &Path| {
        staged(top);
        fs::remove_file(top.join("p")).unwrap();
    };
    assert_eq!(read_tree(args, &missing).0, Some(0));
}

#[test]
fn a_file_with_other_line_ends_goes() {
    goes("p/y", &|top| {
        git(top, &["config", "core.autocrlf", "input"]);
        put(top, "p/y", "one\r\ntwo\r\n");
        git(top, &["add", "p/y"]);
    });
}

#[test]
fn a_directory_in_the_place_of_a_staged_file_stays() {
    stays(&|top| {
        stage(top, "p/y");
        fs::remove_file(top.join("p/y")).unwrap();
        put(top, "p/y/in", "mine\n");
    });
}

#[test]
fn an_untracked_file_beside_a_staged_one_stays() {
    stays(&|top| {
        stage(top, "p/y");
        put(top, "p/u", "mine\n");
    });
}

#[cfg(unix)]
#[test]
fn a_changed_file_mode_stays() {
    use std::os::unix::fs::PermissionsExt;
    let executable = |top: &Path| {
        stage(top, "p/y");
        fs::set_permissions(top.join("p/y"), fs::Permissions::from_mode(0o755)).unwrap();
    };
    stays(&executable);
    goes("p/y", &|top| {
        git(top, &["config", "core.fileMode", "false"]);
        git(top, &["config", "core.trustctime", "false"]);
        executable(top);
    });
}

/// git compares whole seconds. The entry gets the second of the file's times and another fraction,
/// so that the clock does not decide.
#[cfg(unix)]
#[test]
fn a_mode_that_does_not_count_changes_nothing_in_the_same_second() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let other_fraction = |top: &Path, name: &str| {
        let file = fs::metadata(top.join(name)).unwrap();
        let index = top.join(".git/index");
        let mut bytes = fs::read(&index).unwrap();
        let at = bytes.windows(4).position(|w| w == b"p/y\0").unwrap() - 62;
        let other = |nsec: i64| ((nsec + 500_000_000) % 1_000_000_000) as u32;
        let times = [
            file.ctime() as u32,
            other(file.ctime_nsec()),
            file.mtime() as u32,
            other(file.mtime_nsec()),
        ];
        for (i, time) in times.iter().enumerate() {
            bytes[at + 4 * i..][..4].copy_from_slice(&time.to_be_bytes());
        }
        fs::write(&index, &bytes).unwrap();
        // The checksum: git writes the index again and keeps the times of the entries.
        git(
            top,
            &[
                "-c",
                "index.skipHash=false",
                "update-index",
                "--force-write-index",
            ],
        );
    };
    let chmod = |top: &Path, count: &str| {
        git(top, &["config", "core.fileMode", count]);
        stage(top, "p/y");
        fs::set_permissions(top.join("p/y"), fs::Permissions::from_mode(0o755)).unwrap();
        other_fraction(top, "p/y");
    };
    goes("p/y", &|top| chmod(top, "false"));
    stays(&|top| chmod(top, "true"));
}

#[cfg(unix)]
#[test]
fn a_changed_link_stays() {
    use std::os::unix::fs::symlink;
    let link = |top: &Path| {
        symlink("o", top.join("p/l")).unwrap();
        git(top, &["add", "p/l"]);
    };
    goes("p/l", &link);
    stays(&|top| {
        link(top);
        fs::remove_file(top.join("p/l")).unwrap();
        symlink("x", top.join("p/l")).unwrap();
    });
    stays(&|top| {
        link(top);
        fs::remove_file(top.join("p/l")).unwrap();
        put(top, "p/l", "o");
    });
}

/// `read-tree -m -u` refuses instead of writing an index that `write-tree` refuses.
#[test]
fn a_file_and_a_path_below_it_are_never_both_in_the_index() {
    for options in [&["-m", "-u"][..], &["-n", "-m", "-u"]] {
        let dir = repository();
        let top = dir.path();
        stage(top, "p/y");
        fs::remove_dir_all(top.join("p")).unwrap();
        let before = git(top, &["ls-files", "-s"]);
        let args = [&["read-tree"], options, &["HEAD", "file"]].concat();
        let out = run(env!("CARGO_BIN_EXE_arks"), top, &args);
        assert_eq!(out.status.code(), Some(128), "{out:?}");
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(text.contains("Entry 'p/y' not uptodate."), "{text}");
        assert_eq!(git(top, &["ls-files", "-s"]), before);
        assert!(!top.join("p").exists());
    }
}
