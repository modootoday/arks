//! A split and a sparse index of git: what arks does with an index that it cannot read yet.
//!
//! Cite: <https://git-scm.com/docs/git-update-index#_split_index>,
//! <https://git-scm.com/docs/git-sparse-checkout>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, line: &str) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "n");
        command.env(format!("GIT_{role}_EMAIL"), "n@example.invalid");
    }
    command
        .current_dir(dir)
        .args(line.split_whitespace())
        .stdin(Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .output()
        .unwrap()
}

fn git(dir: &Path, line: &str) -> String {
    let out = run("git", dir, line);
    assert!(out.status.success(), "git {line}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `in/f`, `out/g` and `t` in two commits, and an index that `line` has made.
fn repository(dir: &Path, line: &str) {
    git(dir, "init -q -b main");
    fs::create_dir(dir.join("in")).unwrap();
    fs::create_dir(dir.join("out")).unwrap();
    for text in ["1", "2"] {
        for name in ["in/f", "out/g", "t"] {
            fs::write(dir.join(name), text).unwrap();
        }
        git(dir, "add in out t");
        git(dir, &format!("commit -q -m {text}"));
    }
    git(dir, line);
}

/// `line` makes the index, which has the extension `name` then.
fn check(line: &str, name: &[u8]) {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    repository(dir, line);
    let index = dir.join(".git/index");
    let made = fs::read(&index).unwrap();
    assert!(made.windows(4).any(|bytes| bytes == name));
    let has_g = dir.join("out/g").exists();
    for (line, t, status) in [
        ("fsck", "edit", " M t\n"),
        ("reset -q --soft HEAD", "edit", " M t\n"),
        ("reset -q", "edit", " M t\n"),
        ("reset -q --hard", "2", ""),
        ("checkout -q -f", "2", ""),
        ("switch -q -f main", "2", ""),
        ("read-tree --reset HEAD", "edit", " M t\n"),
    ] {
        fs::write(dir.join("t"), "edit").unwrap();
        fs::write(&index, &made).unwrap();
        let out = run(ARKS, dir, line);
        assert_eq!(out.status.code(), Some(0), "{line}: {out:?}");
        assert_eq!(fs::read_to_string(dir.join("t")).unwrap(), t, "{line}");
        assert_eq!(git(dir, "status --porcelain"), status, "{line}");
        assert_eq!(dir.join("out/g").exists(), has_g, "{line}");
        git(dir, "fsck");
    }
    // The other commit has another `out/g`.
    fs::write(&index, &made).unwrap();
    let out = run(ARKS, dir, "reset -q HEAD~1");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let status = git(dir, "status --porcelain");
    assert!(!status.contains('D'), "{status}");
    assert_eq!(dir.join("out/g").exists(), has_g);
    fs::write(&index, &made).unwrap();
    let out = run(ARKS, dir, "status --porcelain");
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(!error.contains("corrupt"), "{error}");
    assert_eq!(fs::read(&index).unwrap(), made);
    match error.contains("arks cannot read an index") {
        true => assert_eq!(out.status.code(), Some(128)),
        false => assert_eq!(out.status.code(), Some(0)),
    }
}

#[test]
fn a_split_index_is_replaced_and_not_called_corrupt() {
    check("update-index --split-index", b"link");
}

#[test]
fn a_sparse_index_is_replaced_and_no_file_is_deleted() {
    check("sparse-checkout set --cone --sparse-index in", b"sdir");
}

/// Not yet as git, which ends with 0 here: arks cannot read a tree with a name that is not UTF-8
/// (#1674). Until then the commands that replace an index leave it as it is. The file name is
/// made on Linux only: macOS and Windows refuse it.
#[cfg(target_os = "linux")]
#[test]
fn a_tree_with_a_name_that_is_not_utf_8_does_not_replace_the_index() {
    use std::os::unix::ffi::OsStrExt;
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, "init -q -b main");
    fs::write(dir.join(std::ffi::OsStr::from_bytes(b"caf\xe9")), "1").unwrap();
    git(dir, "add .");
    git(dir, "commit -q -m 1");
    let index = dir.join(".git/index");
    let made = fs::read(&index).unwrap();
    for line in ["reset", "reset --hard", "checkout -f"] {
        let out = run(ARKS, dir, line);
        let error = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(1), "{line}: {error}");
        assert!(error.contains("bad tree entry"), "{line}: {error}");
        assert_eq!(fs::read(&index).unwrap(), made, "{line}");
    }
}
