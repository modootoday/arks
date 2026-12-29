//! A command that writes a file records in the index what the file is, so that the next command
//! does not have to read it.
//!
//! <https://git-scm.com/docs/racy-git>
#![cfg(unix)]

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

fn sh(dir: &Path, script: &str) -> String {
    let out = Command::new("sh")
        .args(["-ec", script])
        .current_dir(dir)
        .env("P", env!("CARGO_BIN_EXE_arks"))
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The number and the size that the index of `repo` has for `name`.
fn recorded(repo: &Path, name: &str) -> (u64, u64) {
    let entry = sh(repo, &format!("\"$P\" ls-files --debug {name}"));
    let value = |key: &str| {
        let at = entry.find(key).unwrap_or_else(|| panic!("{key} {entry}"));
        let digits = entry[at + key.len()..].trim_start();
        let end = digits.find(|c: char| !c.is_ascii_digit());
        digits[..end.unwrap_or(digits.len())].parse().unwrap()
    };
    (value("ino: "), value("size: "))
}

/// `base` has `f` and `g`. `main` has another `g`, `side` another `f` and a new file `n`.
fn repository(dir: &Path) {
    sh(
        dir,
        "\"$P\" init -q -b main r; cd r; echo 1 >f; echo 1 >g; \"$P\" add f g
        \"$P\" commit -qm base; \"$P\" checkout -q -b side; echo 22 >f; echo n >n
        \"$P\" add f n; \"$P\" commit -qm side; \"$P\" checkout -q main
        echo 333 >g; \"$P\" commit -qam main",
    );
}

#[test]
fn written_files_are_recorded() {
    for (name, command, place) in [
        ("clone", "\"$P\" clone -q -b side r c", "c"),
        ("worktree", "\"$P\" -C r worktree add -q ../w side", "w"),
        ("cherry-pick", "\"$P\" -C r cherry-pick side", "r"),
        ("rebase", "\"$P\" -C r rebase -q main side", "r"),
        (
            "pull",
            "\"$P\" -C r pull -q --rebase . side; \"$P\" -C r status -s",
            "r",
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        repository(tmp.path());
        sh(tmp.path(), command);
        let place = tmp.path().join(place);
        for file in ["f", "n"] {
            let meta = std::fs::symlink_metadata(place.join(file)).unwrap();
            let is = (u64::from(meta.ino() as u32), meta.len());
            assert_eq!(recorded(&place, file), is, "{name}: {file}");
        }
    }
}

/// A link has the length of its target.
#[test]
fn a_written_link_is_recorded() {
    let tmp = tempfile::tempdir().unwrap();
    sh(
        tmp.path(),
        "\"$P\" init -q -b main r; cd r; ln -s target l; \"$P\" add l; \"$P\" commit -qm b
        cd ..; \"$P\" clone -q r c",
    );
    let place = tmp.path().join("c");
    let meta = std::fs::symlink_metadata(place.join("l")).unwrap();
    assert_eq!(meta.len(), 6);
    assert_eq!(
        recorded(&place, "l"),
        (u64::from(meta.ino() as u32), meta.len())
    );
}
