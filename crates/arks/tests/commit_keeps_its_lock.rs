//! What `commit` stages itself is in `index.lock` until the branch has moved. Its hooks and its
//! editor are told of that file, and a commit that they stop leaves the index as it was.
//!
//! Cite: <https://git-scm.com/docs/git-commit>, <https://git-scm.com/docs/githooks>. Expected
//! values: git 2.43.0 and git 2.56.1.
#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

struct Repo {
    tmp: TempDir,
}

fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Says which index the caller names, and whether the lock is there.
const TELL: &str = r#"echo "$GIT_INDEX_FILE $(ls .git/index.lock 2>/dev/null) $(pwd -P) ${GIT_PREFIX-no}" >"$LOG"; "#;

impl Repo {
    /// `f` is edited, the change of `g` is staged, and `h` is new.
    fn new() -> Self {
        let repo = Self {
            tmp: tempfile::tempdir().unwrap(),
        };
        repo.ok("init -q -b main .");
        for name in ["f", "g", "h"] {
            repo.write(name, "1\n");
        }
        repo.ok("add f g");
        repo.ok("commit -q -m one");
        repo.write("f", "2\n");
        repo.write("g", "2\n");
        repo.ok("add g");
        fs::create_dir_all(repo.dir().join(".git/hooks")).unwrap();
        repo
    }

    fn dir(&self) -> &Path {
        self.tmp.path()
    }

    fn log(&self) -> PathBuf {
        self.dir().join(".git/told")
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.dir().join(name), text).unwrap();
    }

    fn run_in(&self, below: &str, line: &str) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
            command.env_remove(name);
        }
        let editor = self.dir().join(".git/editor");
        let mut child = command
            .current_dir(self.dir().join(below))
            .args(line.split_whitespace())
            .env("ARKS_PERSONALITY", "git")
            .env("ARKS", env!("CARGO_BIN_EXE_arks"))
            .env("LOG", self.log())
            .env("HOME", self.dir())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "")
            .env(
                "GIT_EDITOR",
                if editor.exists() {
                    editor.as_os_str()
                } else {
                    "true".as_ref()
                },
            )
            .env("GIT_AUTHOR_NAME", "n")
            .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
            .env("GIT_COMMITTER_NAME", "n")
            .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // For `-p`; the other commands may end before they read it.
        let _ = child.stdin.take().unwrap().write_all(b"y\ny\n");
        child.wait_with_output().unwrap()
    }

    fn run(&self, line: &str) -> Output {
        self.run_in("", line)
    }

    fn ok(&self, line: &str) -> String {
        let out = self.run(line);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{line}: {error}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn hook(&self, name: &str, body: &str) {
        executable(&self.dir().join(".git/hooks").join(name), body);
    }

    /// The files of `HEAD`, what is staged, and the lock files that are left.
    fn state(&self) -> String {
        let head = self.ok("ls-tree --name-only HEAD").replace('\n', " ");
        let staged = self.ok("diff --cached --name-status");
        let staged = staged.replace('\t', ":").replace('\n', " ");
        let left = fs::read_dir(self.dir().join(".git")).unwrap().flatten();
        let left = left
            .map(|e| e.file_name().into_string().unwrap())
            .filter(|name| name.contains(".lock") || name.contains("next-index"))
            .collect::<Vec<_>>()
            .join(" ");
        format!("{head}| {staged}| {left}")
    }

    /// What a hook or an editor with [`TELL`] was told, without the place and the process.
    fn told(&self) -> String {
        let told = fs::read_to_string(self.log()).unwrap();
        let place = self.dir().canonicalize().unwrap();
        // The resolved name first: on macOS it ends with the other one.
        let told = told.replace(&format!("{}/", place.display()), "");
        let told = told.replace(&format!("{}/", self.dir().display()), "");
        let told = told.replace(place.to_str().unwrap(), "TOP");
        let Some((before, after)) = told.trim_end().split_once("next-index-") else {
            return told.trim_end().to_string();
        };
        let after = after.trim_start_matches(|c: char| c.is_ascii_digit());
        format!("{before}next-index-N{after}")
    }
}

/// The commits that stage something, and what they commit of `f` and `g`.
const STAGING: [&str; 4] = [
    "commit -q -a -m x",
    "commit -q -i -m x f",
    "commit -q -p -m x",
    "commit -q -m x -- f",
];

const ADD: &str = r#""$ARKS" add h"#;

#[test]
fn a_hook_that_stops_the_commit_leaves_the_index() {
    for line in STAGING {
        for (name, body) in [
            ("pre-commit", "exit 1"),
            ("pre-commit", &format!("{ADD}; exit 1")),
            ("commit-msg", &format!("{ADD}; exit 1")),
            ("pre-commit", "kill -9 $$"),
        ] {
            let repo = Repo::new();
            repo.hook(name, body);
            assert_eq!(repo.run(line).status.code(), Some(1), "{line}, {body}");
            assert_eq!(repo.state(), "f g | M:g | ", "{line}, {body}");
        }
        // The same with an empty message.
        let repo = Repo::new();
        let line = line.replace(" -m x", "");
        assert_eq!(repo.run(&line).status.code(), Some(1), "{line}");
        assert_eq!(repo.state(), "f g | M:g | ", "{line}");
    }
    // A plain commit stages nothing itself: what its hook has staged stays.
    let repo = Repo::new();
    repo.hook("pre-commit", &format!("{ADD}; exit 1"));
    assert_eq!(repo.run("commit -q -m x").status.code(), Some(1));
    assert_eq!(repo.state(), "f g | M:g A:h | ");
}

#[test]
fn hooks_and_editor_are_told_of_the_lock_file() {
    for (line, told) in [
        ("commit -q -m x", ".git/index  TOP "),
        ("commit -q -a -m x", ".git/index.lock .git/index.lock TOP "),
        (
            "commit -q -i -m x f",
            ".git/index.lock .git/index.lock TOP ",
        ),
        ("commit -q -p -m x", ".git/index.lock .git/index.lock TOP "),
        (
            "commit -q -m x -- f",
            ".git/next-index-N.lock .git/index.lock TOP ",
        ),
    ] {
        for name in ["pre-commit", "prepare-commit-msg", "commit-msg"] {
            let repo = Repo::new();
            repo.hook(name, TELL);
            repo.ok(line);
            assert_eq!(repo.told(), told.trim_end(), "{line}, {name}");
        }
        let repo = Repo::new();
        repo.hook("post-commit", TELL);
        repo.ok(line);
        assert_eq!(repo.told(), ".git/index  TOP", "{line}");

        let repo = Repo::new();
        executable(
            &repo.dir().join(".git/editor"),
            &format!(r#"{TELL} echo m >"$1""#),
        );
        let line = line.replace(" -m x", "");
        repo.ok(&line);
        assert_eq!(repo.told(), told.trim_end(), "{line}, editor");
        assert_eq!(repo.ok("log -1 --format=%s"), "m\n");
    }
    // The editor starts at the top, as a hook does.
    let repo = Repo::new();
    executable(
        &repo.dir().join(".git/editor"),
        &format!(r#"{TELL} echo m >"$1""#),
    );
    fs::create_dir(repo.dir().join("d")).unwrap();
    assert!(repo.run_in("d", "commit -q").status.success());
    assert_eq!(repo.told(), ".git/index  TOP d/");
}

#[test]
fn what_a_hook_stages_goes_where_git_puts_it() {
    // The hook, `HEAD` and what is staged afterwards, for all changes and for a path.
    for (name, body, all, path) in [
        ("pre-commit", ADD, "f g h | | ", "f g h | M:g D:h | "),
        ("prepare-commit-msg", ADD, "f g | A:h | ", "f g | M:g | "),
        ("post-commit", ADD, "f g | A:h | ", "f g | M:g A:h | "),
        // Without the name of the lock file the index is locked.
        (
            "pre-commit",
            r#"unset GIT_INDEX_FILE; "$ARKS" add h 2>/dev/null; test $? = 128"#,
            "f g | | ",
            "f g | M:g | ",
        ),
    ] {
        for line in STAGING {
            let repo = Repo::new();
            repo.hook(name, body);
            repo.ok(line);
            let expected = if line.contains("--") { path } else { all };
            assert_eq!(repo.state(), expected, "{line}, {name}: {body}");
        }
    }
}

#[test]
fn a_commit_inside_of_a_hook_ends() {
    let inner = r#"rm .git/hooks/pre-commit; "$ARKS" commit -q -m inner"#;
    for (line, code, after) in [
        ("commit -q -m x", 1, "f g | | "),
        ("commit -q -a -m x", 1, "f g | M:f | "),
        ("commit -q -m x -- f", 1, "f g | M:f M:g | "),
        ("commit -q -a --amend -m x", 128, "f g | M:f | "),
    ] {
        let repo = Repo::new();
        repo.hook("pre-commit", inner);
        assert_eq!(repo.run(line).status.code(), Some(code), "{line}");
        assert_eq!(repo.state(), after, "{line}");
        assert_eq!(repo.ok("rev-list --count HEAD"), "2\n", "{line}");
        assert_eq!(repo.ok("log -1 --format=%s"), "inner\n", "{line}");
    }
}

#[test]
fn a_lock_file_that_a_hook_took_away_is_named_after_the_commit() {
    for line in ["commit -q -a -m x", "commit -q -m x -- f"] {
        let repo = Repo::new();
        repo.hook("commit-msg", "rm .git/index.lock");
        let out = repo.run(line);
        assert_eq!(out.status.code(), Some(128), "{line}");
        let error = String::from_utf8(out.stderr).unwrap();
        let first = "fatal: repository has been updated, but unable to write\nnew index file. ";
        assert!(error.starts_with(first), "{line}: {error}");
        assert_eq!(repo.ok("rev-list --count HEAD"), "2\n", "{line}");
        assert!(repo.ok("diff --cached --name-only").contains("f\n"));
    }
}

#[test]
fn a_commit_without_an_index_makes_one() {
    for line in ["commit -q --allow-empty -m x", "commit -q -a -m x"] {
        let repo = Repo::new();
        fs::remove_file(repo.dir().join(".git/index")).unwrap();
        repo.ok(line);
        assert!(repo.dir().join(".git/index").is_file(), "{line}");
        assert_eq!(repo.ok("ls-files"), "", "{line}");
    }
}

#[test]
fn an_index_that_cannot_be_read_counts_before_a_lock() {
    for line in [
        "commit -q -m x",
        "commit -q -a -m x",
        "commit -q -m x -- f",
        "stash",
    ] {
        // Beside a lock alone, `stash` ends with 1 and other words.
        for broken in [true, false]
            .into_iter()
            .filter(|broken| *broken || line != "stash")
        {
            let repo = Repo::new();
            fs::write(repo.dir().join(".git/index.lock"), "").unwrap();
            if broken {
                fs::write(repo.dir().join(".git/index"), "bad").unwrap();
            }
            let out = repo.run(line);
            assert_eq!(out.status.code(), Some(128), "{line}");
            let error = String::from_utf8(out.stderr).unwrap();
            assert_eq!(!error.contains("File exists"), broken, "{line}: {error}");
            assert!(repo.dir().join(".git/index.lock").is_file(), "{line}");
        }
    }
}
