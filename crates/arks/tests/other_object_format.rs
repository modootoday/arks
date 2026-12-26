//! A SHA-1 and a SHA-256 repository do not exchange objects: `fetch`, `pull`, `push` and
//! `submodule add` by path are refused with the exit code of stock git, and nothing is written.
//! The wording of git changes between versions, so arks' own text is tested by itself.

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .env("GIT_CONFIG_VALUE_0", "always")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn git(cwd: &Path, args: &[&str]) {
    let (code, text) = run("git", cwd, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
}

fn repo(root: &Path, format: &str) -> PathBuf {
    let dir = root.join(format);
    std::fs::create_dir(&dir).unwrap();
    let object_format = format!("--object-format={format}");
    git(&dir, &["init", "-q", "-b", "main", &object_format]);
    std::fs::write(dir.join("file"), format).unwrap();
    git(&dir, &["add", "file"]);
    git(&dir, &["commit", "-qm", format]);
    git(&dir, &["tag", format]);
    dir
}

/// Every file below `dir` with its content, but `FETCH_HEAD`, which git empties first.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if !path.ends_with("FETCH_HEAD") {
                let content = std::fs::read(&path).unwrap();
                all.push((path, content));
            }
        }
    }
    all.sort();
    all
}

/// `file:///tmp/r`, and `file:///C:/tmp/r` on Windows.
fn file_url(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    format!("file:///{}", path.trim_start_matches('/'))
}

#[test]
fn transfers_by_path_are_refused_and_write_nothing() {
    for (own, other) in [("sha1", "sha256"), ("sha256", "sha1")] {
        let tmp = TempDir::new().unwrap();
        let dir = repo(tmp.path(), own);
        let peer = repo(tmp.path(), other);
        let path = format!("../{other}");
        let url = file_url(&peer);
        git(&dir, &["remote", "add", "peer", &path]);
        let before = (files(&dir), files(&peer));
        for args in [
            &["fetch", &path][..],
            &["fetch", &path, "main:new"],
            &["fetch", &url, "main:new"],
            &["fetch", "peer"],
            &["fetch", "--dry-run", "peer"],
            &["pull", &path, "main"],
            &["fetch-pack", &path, "refs/heads/main"],
            &["push", &path, "main:new"],
            &["push", &url, "main:new"],
            &["push", &path, ":main"],
            &["push", "--dry-run", &path, "main:new"],
            &["push", "--all", "peer"],
            &["send-pack", &path, "main:refs/heads/new"],
        ] {
            let (code, text) = run(ARKS, &dir, args);
            assert_eq!(code, run("git", &dir, args).0, "{args:?}");
            assert_ne!(code, Some(0), "{args:?}");
            let refused = [
                format!("mismatched algorithms: client {own}; server {other}"),
                "the receiving end does not support this repository's hash algorithm".to_string(),
            ];
            assert!(refused.iter().any(|r| text.contains(r)), "{args:?}: {text}");
            let after = (files(&dir), files(&peer));
            assert!(after == before, "{own} {args:?} wrote something");
        }
    }
}

#[test]
fn the_other_remotes_are_still_fetched() {
    for args in [
        &["fetch", "--multiple", "bad", "good"][..],
        &["fetch", "--all"],
        &["fetch", "--multiple", "bad"],
        &["remote", "update"],
        &["remote", "add", "-f", "more", "../sha256"],
    ] {
        let fetch = |program: &str| {
            let tmp = TempDir::new().unwrap();
            let dir = repo(tmp.path(), "sha1");
            repo(tmp.path(), "sha256");
            git(tmp.path(), &["clone", "-q", "sha1", "friend"]);
            git(&dir, &["remote", "add", "bad", "../sha256"]);
            git(&dir, &["remote", "add", "good", "../friend"]);
            let (code, _) = run(program, &dir, args);
            (code, dir.join(".git/refs/remotes/good/main").exists())
        };
        let got = fetch(ARKS);
        assert_eq!(got, fetch("git"), "{args:?}");
        assert_eq!(got.0, Some(1), "{args:?}");
    }
}

#[test]
fn a_submodule_of_the_other_format_is_refused() {
    let add = |program: &str| {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let dir = repo(&root, "sha256");
        let peer = repo(&root, "sha1");
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        let args = ["submodule", "add", "-q", peer.to_str().unwrap(), "sub"];
        let first = run(program, &dir, &args);
        assert!(std::fs::read(dir.join(".git/index")).unwrap() == index);
        let again = run(program, &dir, &args);
        assert!(std::fs::read(dir.join(".git/index")).unwrap() == index);
        (
            (first.0, again.0, dir.join(".gitmodules").exists()),
            first.1,
        )
    };
    let (got, text) = add(ARKS);
    assert_eq!(got, add("git").0);
    assert_eq!(got, (Some(128), Some(128), false));
    assert!(text.contains("'sub/' does not have a commit checked out"));
    assert!(text.ends_with("fatal: Failed to add submodule 'sub'\n"));
}
