//! `am` with a patch that needs a directory where `HEAD` has a file, or the other way round:
//! refused, and the files there stay, with their uncommitted edits.
//!
//! git-am(1): "The command ... applies the patch"; git-apply(1) does not write over what is
//! in the way. <https://git-scm.com/docs/git-am>
//!
//! Stock git 2.43.0 (host, advisory) ends with 128 and keeps the edit; it runs too when it
//! is installed. arks changes nothing at all.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn command(tool: &str, dir: &Path) -> Command {
    let mut c = match tool {
        "arks" => Command::new(env!("CARGO_BIN_EXE_arks")),
        // arks-oracle: stock git is invoked strictly as a test oracle.
        _ => Command::new("git"),
    };
    c.current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

fn tools() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    if git.is_ok_and(|o| o.status.success()) {
        vec!["arks", "git"]
    } else {
        vec!["arks"]
    }
}

fn arks(dir: &Path, args: &[&str]) -> String {
    let out = command("arks", dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "arks {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn commit(dir: &Path, file: &str, text: &str, message: &str) {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    arks(dir, &["add", file]);
    arks(dir, &["commit", "-q", "-m", message]);
}

/// `HEAD` has `ours`, the patch adds `theirs`; one of them is a directory of the other.
fn repository(ours: &str, theirs: &str) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    commit(r, "f", "1\n", "one");
    arks(r, &["checkout", "-q", "-b", "side"]);
    commit(r, theirs, "theirs\n", "side");
    let patch = arks(r, &["format-patch", "-1", "--stdout"]);
    arks(r, &["checkout", "-q", "main"]);
    // The directory of the other branch is gone before a file takes its name.
    if let Some((dir, _)) = theirs.split_once('/') {
        let _ = fs::remove_dir(r.join(dir));
    }
    commit(r, ours, "ours\n", "two");
    fs::write(r.join(".git/p.patch"), patch).unwrap();
    tmp
}

#[test]
fn a_file_against_a_directory_is_refused() {
    for (ours, theirs) in [("new/q", "new"), ("new", "new/q"), ("new", "new/a/b")] {
        for args in [&["am", ".git/p.patch"][..], &["am", "-3", ".git/p.patch"]] {
            for edited in [true, false] {
                for tool in tools() {
                    let tmp = repository(ours, theirs);
                    let r = tmp.path();
                    let text = if edited { "ours\nedited\n" } else { "ours\n" };
                    fs::write(r.join(ours), text).unwrap();
                    let before = arks(r, &["status", "--porcelain"]);
                    let head = arks(r, &["rev-parse", "HEAD"]);
                    let out = command(tool, r).args(args).output().unwrap();
                    let ctx = format!(
                        "{tool} {args:?}, {theirs} onto {ours}, edited: {edited}: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                    assert_ne!(out.status.code(), Some(0), "{ctx}");
                    assert_eq!(arks(r, &["rev-parse", "HEAD"]), head, "{ctx}");
                    if edited || tool == "arks" {
                        assert_eq!(fs::read_to_string(r.join(ours)).unwrap(), text, "{ctx}");
                    }
                    if tool == "arks" {
                        assert_eq!(out.status.code(), Some(128), "{ctx}");
                        assert_eq!(arks(r, &["status", "--porcelain"]), before, "{ctx}");
                    }
                }
            }
        }
    }
}
