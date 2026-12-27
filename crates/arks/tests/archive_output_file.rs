//! `archive --output` writes its file as git does.
//!
//! Primary: <https://git-scm.com/docs/git-archive> (`-o`). The messages, statuses and contents
//! are those of git 2.43.0 and 2.56.1.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn arks(dir: &Path, args: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com");
    }
    command
        .current_dir(dir)
        .args(args.split(' '))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap()
}

/// `r` with the file `d/g` in a commit.
fn repository() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().join("r");
    fs::create_dir_all(r.join("d")).unwrap();
    fs::write(r.join("d/g"), "1\n").unwrap();
    for args in ["init -q -b main", "add d", "commit -qm one"] {
        let out = arks(&r, args);
        assert!(out.status.success(), "{args}: {out:?}");
    }
    (dir, r)
}

#[test]
fn a_file_that_is_there_is_written_anew() {
    let (_dir, r) = repository();
    let long = "x".repeat(20_000);
    fs::write(r.join("d/o.tar"), long).unwrap();
    let to_standard = arks(&r.join("d"), "archive HEAD");
    assert!(to_standard.status.success() && !to_standard.stdout.is_empty());
    for _ in 0..2 {
        let out = arks(&r.join("d"), "archive -o o.tar HEAD");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "");
        assert_eq!(out.status.code(), Some(0));
        assert!(out.stdout.is_empty());
        assert!(fs::read(r.join("d/o.tar")).unwrap() == to_standard.stdout);
    }
    let out = arks(&r, "archive -o d/o.tar --list");
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    let list = fs::read_to_string(r.join("d/o.tar")).unwrap();
    assert_eq!(list, "tar\ntgz\ntar.gz\nzip\n");
}

#[test]
fn a_refused_archive_leaves_an_empty_file() {
    let (_dir, r) = repository();
    for args in ["nope", "HEAD nope", "--format=bad HEAD"] {
        fs::write(r.join("o"), "before").unwrap();
        let out = arks(&r, &format!("archive -o o {args}"));
        assert_eq!(out.status.code(), Some(128), "{args}: {out:?}");
        assert_eq!(fs::read(r.join("o")).unwrap(), b"", "{args}");
    }
}

#[test]
fn a_file_that_cannot_be_opened_is_named_from_the_top() {
    let (_dir, r) = repository();
    let place = r.join("d");
    let out = arks(&place, "archive -o nodir/x HEAD");
    let errors = String::from_utf8_lossy(&out.stderr);
    let expected = "fatal: could not open 'd/nodir/x' for writing: ";
    assert!(errors.starts_with(expected), "{errors}");
    assert!(!errors.contains("os error"), "{errors}");
    assert_eq!(out.status.code(), Some(128));
    assert!(!place.join("nodir").exists());
}

#[cfg(unix)]
#[test]
fn a_device_takes_the_archive() {
    let (_dir, r) = repository();
    let out = arks(&r, "archive -o /dev/null HEAD");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
}
