//! `update-index` writes the index, and prints then: an output that cannot be written does not
//! keep a file from being staged.
//!
//! Compared with git 2.43.0 and 2.56.1.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

fn arks(dir: &Path, line: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(line.split_whitespace())
        .stdin(Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "");
    command
}

fn text(command: &mut Command) -> String {
    let out = command.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_file_is_staged_when_the_output_has_no_reader() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    text(&mut arks(dir, "init -q -b main"));
    fs::write(dir.join("new"), "n").unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let status = arks(dir, "update-index --verbose --add new")
        .stdout(writer)
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success(), "{status}");
    assert_eq!(text(&mut arks(dir, "ls-files")), "new\n");
}

#[cfg(target_os = "linux")]
#[test]
fn a_file_is_staged_when_the_output_is_full() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    text(&mut arks(dir, "init -q -b main"));
    fs::write(dir.join("new"), "n").unwrap();
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let out = arks(dir, "update-index --verbose --add new")
        .stdout(full)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(128), "{out:?}");
    let named = "fatal: write failure on standard output: No space left on device\n";
    assert_eq!(String::from_utf8_lossy(&out.stderr), named);
    assert_eq!(text(&mut arks(dir, "ls-files")), "new\n");
}
