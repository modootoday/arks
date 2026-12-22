//! `diff --histogram` against stock git: the numbers of added and removed lines of many small
//! files. Skipped when `git` is not on PATH.

use std::fs;
use std::path::Path;
use std::process::Command;

const FILES: usize = 300;

fn run(dir: &Path, program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {args:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Numbers below `limit`, the same ones in each run (Knuth, MMIX).
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = (self.0)
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % limit
    }
}

/// Both sides of one file: few different lines, so that most of them have copies.
fn sides(numbers: &mut Numbers, file: usize) -> [String; 2] {
    let kinds = [2, 3, 5, 9, 30][file % 5];
    // Every tenth file has lines with more than 64 copies.
    let length = if file.is_multiple_of(10) { 170 } else { 25 };
    let old: Vec<usize> = (0..length).map(|_| numbers.below(kinds)).collect();
    let mut new = old.clone();
    for _ in 0..1 + numbers.below(5) {
        let at = numbers.below(new.len());
        let to = (at + numbers.below(6)).min(new.len());
        if numbers.below(2) == 0 {
            new.drain(at..to);
            new.push(numbers.below(kinds));
        } else {
            let more: Vec<usize> = (at..to).map(|_| numbers.below(kinds)).collect();
            new.splice(at..at, more);
        }
    }
    [old, new].map(|side| side.iter().map(|line| format!("line {line}\n")).collect())
}

#[test]
fn histogram_changes_as_many_lines_as_git() {
    let git = Command::new("git").arg("--version").output();
    if !git.is_ok_and(|out| out.status.success()) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    run(dir, "git", &["init", "-q"]);
    run(dir, "git", &["config", "core.autocrlf", "false"]);
    let mut numbers = Numbers(1);
    let files: Vec<[String; 2]> = (0..FILES).map(|n| sides(&mut numbers, n)).collect();
    for side in 0..2 {
        for (n, file) in files.iter().enumerate() {
            fs::write(dir.join(format!("{n:03}")), &file[side]).unwrap();
        }
        if side == 0 {
            run(dir, "git", &["add", "."]);
        }
    }
    for args in [
        &["diff", "--histogram", "--numstat"][..],
        &["diff", "--histogram", "--numstat", "-w"],
        &["diff", "--histogram", "--shortstat"],
        &["-c", "diff.algorithm=histogram", "diff", "--numstat"],
    ] {
        let expected = run(dir, "git", args);
        let ours = run(dir, env!("CARGO_BIN_EXE_arks"), args);
        for (ours, expected) in ours.lines().zip(expected.lines()) {
            assert_eq!(ours, expected, "{args:?} (left: arks, right: git)");
        }
        assert_eq!(ours.lines().count(), expected.lines().count(), "{args:?}");
    }
}
