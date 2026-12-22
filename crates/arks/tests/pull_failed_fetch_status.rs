//! `pull` ends with 1 when its fetch fails, also where `fetch` alone ends with 128.

use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn code(program: &str, dir: &Path, args: &[&str]) -> Option<i32> {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap()
        .status
        .code()
}

#[test]
fn a_pull_whose_fetch_fails_ends_like_git() {
    let arks = env!("CARGO_BIN_EXE_arks");
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "one"],
    ] {
        assert_eq!(code("git", dir, args), Some(0));
    }
    for source in [&[".", "nosuch"][..], &["../missing", "main"]] {
        let args = |command| [&[command], source].concat();
        assert_eq!(code(arks, dir, &args("fetch")), Some(128), "{source:?}");
        assert_eq!(code("git", dir, &args("pull")), Some(1), "{source:?}");
        assert_eq!(code(arks, dir, &args("pull")), Some(1), "{source:?}");
    }
}
