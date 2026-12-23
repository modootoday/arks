//! Where a change stands when it fits in more than one place, against stock git with
//! `--no-indent-heuristic`. Skipped when `git` is not on PATH.

use std::path::Path;
use std::process::Command;

/// Lines of the old and of the new file, one letter each.
const PAIRS: [(&str, &str); 24] = [
    ("abb", "ba"),
    ("ba", "cbb"),
    ("baa", "ab"),
    ("a", "baa"),
    ("abb", "b"),
    ("ac", "cc"),
    ("caa", "ab"),
    ("ba", "caab"),
    ("aabba", "ab"),
    ("abb", "baba"),
    ("ba", "abbaa"),
    ("ddcca", "dc"),
    ("aba", "bbaaab"),
    ("ababba", "abb"),
    ("baa", "aba"),
    ("acdab", "dacacadab"),
    ("bacdc", "bbababdcacc"),
    ("abac", "abcacacc"),
    ("cddbadd", "cdacbdad"),
    ("cba", "bc"),
    ("abc", "acdb"),
    ("abcdxy", "cadbyx"),
    ("defabc", "abcdef"),
    ("abcabcabc", "abcabcabcabc"),
];

const OPTIONS: [&[&str]; 7] = [
    &[],
    &["--minimal"],
    &["--patience"],
    &["--histogram"],
    &["--anchored=a"],
    &["-w"],
    &["--numstat"],
];

fn run(program: &str, dir: &Path, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Pairs of up to 40 lines, always the same ones.
fn made_up() -> Vec<(String, String)> {
    let mut state = 7u32;
    let mut below = |limit: u32| {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (state >> 16) % limit
    };
    let mut pairs = Vec::new();
    for case in 0..200 {
        let kinds = 2 + case % 12;
        let line = |below: &mut dyn FnMut(u32) -> u32| char::from(b'a' + below(kinds) as u8);
        let old: Vec<char> = (0..1 + below(40)).map(|_| line(&mut below)).collect();
        let mut new = Vec::new();
        for kept in &old {
            match below(8) {
                0 => {}
                1 => new.extend([line(&mut below), *kept]),
                2 => new.extend([*kept, *kept]),
                _ => new.push(*kept),
            }
        }
        new.push(line(&mut below));
        pairs.push((old.into_iter().collect(), new.into_iter().collect()));
    }
    pairs
}

#[test]
fn a_change_stands_where_git_puts_it() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    run("git", dir, &["init", "-q"]);
    let mut pairs: Vec<(String, String)> = (PAIRS.iter())
        .map(|(old, new)| (old.to_string(), new.to_string()))
        .collect();
    pairs.extend(made_up());
    let write = |name: usize, letters: &str| {
        let lines: String = letters.chars().flat_map(|line| [line, '\n']).collect();
        std::fs::write(dir.join(format!("{name:03}")), lines).unwrap();
    };
    for (name, (old, _)) in pairs.iter().enumerate() {
        write(name, old);
    }
    run("git", dir, &["add", "."]);
    for (name, (_, new)) in pairs.iter().enumerate() {
        write(name, new);
    }
    let version = Command::new("git").arg("--version").output().unwrap();
    let all = version.stdout.starts_with(b"git version 2.43.");
    for options in OPTIONS {
        // Later versions choose other lines with `--histogram`.
        if !all && options.contains(&"--histogram") {
            continue;
        }
        let mut args = vec!["diff", "--no-indent-heuristic", "-U1"];
        args.extend(options);
        let git = run("git", dir, &args);
        let arks = run(env!("CARGO_BIN_EXE_arks"), dir, &args);
        let files =
            |text: &str| -> Vec<String> { text.split("diff --git ").map(str::to_string).collect() };
        for (git, arks) in files(&git).iter().zip(&files(&arks)) {
            assert_eq!(git, arks, "git and arks {args:?}");
        }
        assert_eq!(git, arks, "{args:?}");
    }
}

/// Two files of 5,000 lines with many repeated ones and few of them in the same order: with
/// `--minimal` as many changed lines as git, without it hardly more, and a patch that git takes.
#[test]
fn a_large_rewrite_is_a_short_patch() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    run("git", dir, &["init", "-q"]);
    let mut state = 11u32;
    let mut text = || -> String {
        let mut line = |_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            format!("line {}\n", (state >> 16) % 500)
        };
        (0..5000).map(&mut line).collect()
    };
    std::fs::write(dir.join("file"), text()).unwrap();
    run("git", dir, &["add", "file"]);
    std::fs::write(dir.join("file"), text()).unwrap();
    let changed = |program: &str, option: &str| -> usize {
        let args = ["diff", "--no-indent-heuristic", "--numstat", option];
        let counts = run(program, dir, &args);
        let numbers = counts.split('\t').take(2);
        numbers.map(|number| number.parse::<usize>().unwrap()).sum()
    };
    let arks = env!("CARGO_BIN_EXE_arks");
    let shortest = changed("git", "--minimal");
    assert_eq!(changed(arks, "--minimal"), shortest);
    let short = changed(arks, "--diff-algorithm=myers");
    assert!(
        (shortest..shortest + shortest / 20).contains(&short),
        "{short} changed lines, the shortest script has {shortest}"
    );
    let patch = run(arks, dir, &["diff"]);
    let lines = patch.lines().skip(4);
    let lines = lines.filter(|line| line.starts_with(['+', '-']));
    assert_eq!(lines.count(), short, "the counts are those of the patch");
    std::fs::write(dir.join("patch"), patch).unwrap();
    run("git", dir, &["apply", "-R", "--check", "patch"]);
}

/// Files of different length with the same lines at both ends, more than 512 changes between
/// them: the counts are those of the patch.
#[test]
fn the_counts_are_those_of_the_patch() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    run("git", dir, &["init", "-q"]);
    let mut state = 3u32;
    let mut lines = |count: usize, kinds: u32| -> String {
        let line = |_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            format!("line {}\n", (state >> 16) % kinds)
        };
        (0..count).map(line).collect()
    };
    const FILES: usize = 24;
    let mut later = Vec::new();
    for file in 0..FILES {
        let kinds = [10, 200, 400][file % 3];
        let (start, end) = (lines(150, kinds), lines(150, kinds));
        let mut middles = [lines(900, kinds), lines([1, 30, 300][file / 3 % 3], kinds)];
        if file % 2 == 0 {
            middles.reverse();
        }
        let [old, new] = middles.map(|middle| format!("{start}{middle}{end}"));
        std::fs::write(dir.join(format!("{file:02}")), old).unwrap();
        later.push(new);
    }
    run("git", dir, &["add", "."]);
    for (file, text) in later.iter().enumerate() {
        std::fs::write(dir.join(format!("{file:02}")), text).unwrap();
    }
    let arks = env!("CARGO_BIN_EXE_arks");
    let patch = run(arks, dir, &["diff", "-U0"]);
    let counted: String = (patch.split("diff --git ").skip(1).enumerate())
        .map(|(file, part)| {
            let count = |mark| part.lines().skip(4).filter(|l| l.starts_with(mark)).count();
            format!("{}\t{}\t{file:02}\n", count('+'), count('-'))
        })
        .collect();
    assert_eq!(run(arks, dir, &["diff", "--numstat"]), counted);
}
