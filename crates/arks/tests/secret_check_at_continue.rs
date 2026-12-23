//! A key or a password does not come into a commit that `--continue` makes.
//!
//! `commit` refuses one with 128. The same holds for the commit that ends a stop of
//! `cherry-pick`, `revert`, `merge`, `rebase` and `am`, and for `commit --allow-empty`.
//! The stop stays as it is, so the user can repair the file and go on.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const SETUP: &str = "set -e; git() { ARKS_PERSONALITY=git $P \"$@\"; }; git init -q -b main .
echo 0 > f; git add f; git commit -qm base; git checkout -q -b side; echo s > f; git commit -qam side
git format-patch -q -o .git/p main; git checkout -q main; echo m > f; git commit -qam ours; set +e";

/// How to come to a stop, and how to end it.
const STOPS: &[[&str; 2]] = &[
    ["$P cherry-pick side", "$P cherry-pick --continue"],
    ["$P revert --no-edit side", "$P revert --continue"],
    ["$P merge side", "$P merge --continue"],
    [
        "git checkout -q side; $P rebase main",
        "$P rebase --continue",
    ],
    [
        "git checkout -q side; $P rebase --apply main",
        "$P rebase --continue",
    ],
    [
        "git checkout -q side; GIT_SEQUENCE_EDITOR='sed -i.bak s/^pick/edit/' $P rebase -i HEAD~1",
        "$P rebase --continue",
    ],
    ["$P am -3 .git/p/*", "$P am --continue"],
    ["true", "$P commit --allow-empty -m new"],
];

fn sh(dir: &Path, personality: &str, script: &str) -> (Option<i32>, String, String) {
    // Put together here: no text in this file looks like a key.
    let key = format!("id = {}{}", "AKIA", "QZ7XW3NRT5LKD2MV");
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", env!("CARGO_BIN_EXE_arks"))
        .env("KEY", key)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", personality)
        .env_remove("ARKS_SECRET_SCAN")
        .env_remove("ARKS_SECRET_SCAN_BYPASS")
        .output()
        .expect("run sh");
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

const STATE: &str = "$P rev-parse HEAD; $P status --porcelain; cat f
ls .git | grep -E '^(CHERRY|REVERT|MERGE|REBASE)_|^seq|^rebase'";

#[test]
fn a_key_is_refused_and_the_stop_stays() {
    for [stop, end] in STOPS {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let start = format!("{SETUP}\n{stop}; echo \"$KEY\" > f; $P add f");
        let (code, _, err) = sh(dir, "arks", &start);
        assert_eq!(code, Some(0), "{stop}: {err}");
        let before = sh(dir, "arks", STATE).1;
        let (code, _, err) = sh(dir, "arks", end);
        assert_eq!(code, Some(128), "{end}: {err}");
        assert!(err.contains("secret"), "{end}: {err}");
        assert_eq!(sh(dir, "arks", STATE).1, before, "{end}");
        let repaired = format!("echo repaired > f; $P add f; {end}; $P show HEAD:f");
        let (code, out, err) = sh(dir, "arks", &repaired);
        assert_eq!(code, Some(0), "{end}: {err}");
        assert!(out.ends_with("repaired\n"), "{end}: {out}");
    }
}

#[test]
fn called_as_git_nothing_is_checked() {
    for [stop, end] in STOPS {
        let tmp = tempfile::tempdir().unwrap();
        let script = format!("{SETUP}\n{stop}; echo \"$KEY\" > f; $P add f; {end}");
        let (code, _, err) = sh(tmp.path(), "git", &script);
        assert_eq!(code, Some(0), "{end}: {err}");
    }
}

/// An empty commit has nothing to look at, also when HEAD has a key already.
#[test]
fn an_empty_commit_passes() {
    let tmp = tempfile::tempdir().unwrap();
    let script = format!(
        "{SETUP}\necho \"$KEY\" > f; git commit -qam key; $P commit --allow-empty -m empty"
    );
    let (code, _, err) = sh(tmp.path(), "arks", &script);
    assert_eq!(code, Some(0), "{err}");
}
