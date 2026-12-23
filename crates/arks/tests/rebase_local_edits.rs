//! An edit that a rebase did not make is never written over: an `exec` line
//! that leaves one stops the rebase, `--continue` refuses, and a step that
//! needs the file goes back on the list.
//!
//! Git behaviour: git-rebase(1), `--exec` and `--continue`
//! <https://git-scm.com/docs/git-rebase#Documentation/git-rebase.txt---execltcmdgt>.
//! `matches_stock_git` runs every case with stock git as well and compares exit
//! status, output, commits, status and files.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `c1` adds `f`, `c2` changes `a`, `c3` changes `f`.
const SETUP: &str = "set -e; git init -q -b main .; echo a > a; git add a; git commit -qm base
git checkout -q -b topic; echo 1 > f; git add f; git commit -qm c1; echo t > a; git commit -qam c2
echo 3 >> f; git commit -qam c3; git checkout -q main; $MAIN; git commit -qm m; git checkout -q topic";

/// `main` has a file of its own, or conflicts with `c2`.
const PLAIN: &str = "echo m > m; git add m";
const CONFLICT: &str = "echo m > a; git add a";

const CONTINUE: &str = "$P rebase --continue";

/// (commit of `main`, `exec` line after `c1`, steps, does the first stop?)
type Case = (&'static str, &'static str, &'static [&'static str], bool);

const CASES: &[Case] = &[
    (PLAIN, "echo mine >> a", &[CONTINUE], true),
    (PLAIN, "echo mine >> f", &[CONTINUE], true),
    (PLAIN, "echo mine >> a", &["git stash -q", CONTINUE], true),
    (
        PLAIN,
        "echo mine >> f",
        &["git commit -qam own", CONTINUE],
        true,
    ),
    (PLAIN, "echo mine >> a; git add a", &[CONTINUE], true),
    (
        PLAIN,
        "echo mine >> a; git add a; echo x >> a",
        &[CONTINUE],
        true,
    ),
    (PLAIN, "echo mine >> f; false", &[CONTINUE], true),
    (PLAIN, "false", &[CONTINUE], true),
    (PLAIN, "rm f", &[CONTINUE], true),
    (PLAIN, "chmod +x a", &[CONTINUE], true),
    (PLAIN, "echo mine > new", &[], false),
    (PLAIN, "touch a", &[], false),
    (PLAIN, "echo mine >> a", &["$P rebase --abort"], true),
    (
        CONFLICT,
        "true",
        &["echo r > a; git add a; echo mine >> f", CONTINUE],
        true,
    ),
    (
        CONFLICT,
        "true",
        &[
            "echo r > a; git add a; echo mine >> f",
            CONTINUE,
            "git add f",
            CONTINUE,
        ],
        true,
    ),
];

fn sh(dir: &Path, program: &str, script: &str) -> (Option<i32>, String) {
    let out = Command::new("sh")
        .args(["-c", &format!("exec 2>&1\n{script}")])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("TERM", "xterm")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    let text = String::from_utf8_lossy(&out.stdout)
        .replace('\r', "\n")
        .replace("\x1b[K", "");
    let lines = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty() && !l.starts_with("Rebasing ("));
    (out.status.code(), lines.map(|l| format!("{l}\n")).collect())
}

/// What each step says, and what is there in the end.
fn run(program: &str, (main, exec, steps, _): Case) -> Vec<(Option<i32>, String)> {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let setup = SETUP.replace("$MAIN", main);
    let (code, said) = sh(dir, program, &setup);
    assert_eq!(code, Some(0), "{said}");
    // Put the line after the first one of the list.
    let editor = format!(
        "#!/bin/sh\n{{ sed -n 1p \"$1\"; echo '{}'; sed 1d \"$1\"; }} > \"$1.new\"; mv \"$1.new\" \"$1\"\n",
        format_args!("exec {exec}")
    );
    std::fs::write(dir.join(".git/editor"), editor).unwrap();
    let start = "GIT_SEQUENCE_EDITOR='sh .git/editor' $P rebase -i main";
    let mut out = vec![sh(dir, program, start)];
    for step in steps {
        out.push(sh(dir, program, step));
    }
    let state = "git log --format=%s; git status --porcelain; ls -d .git/rebase-merge; cat a f new; ls -l a | cut -c1-10";
    out.push(sh(dir, program, state));
    out
}

/// The words are those of git 2.43. Next to another git only exit status and
/// state count.
fn same_words() -> bool {
    let out = Command::new("git").arg("--version").output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(" 2.43."))
}

fn stock_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

#[test]
fn an_edit_is_kept() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for case in CASES {
        let out = run(ARKS, *case);
        let expected = if case.3 { Some(1) } else { Some(0) };
        assert_eq!(out[0].0, expected, "{case:?}: {out:#?}");
        let edits = case.1.contains("mine >> ") || case.2.iter().any(|s| s.contains("mine >> "));
        let gives_up = case
            .2
            .iter()
            .any(|s| s.contains("abort") || s.contains("stash"));
        if edits && !gives_up {
            let files = &out.last().unwrap().1;
            assert!(files.contains("mine"), "{case:?}: {out:#?}");
        }
    }
}

#[test]
fn matches_stock_git() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for case in CASES {
        let (mut git, mut arks) = (run("git", *case), run(ARKS, *case));
        if !same_words() {
            for out in [&mut git, &mut arks] {
                let steps = out.len() - 1;
                out[..steps].iter_mut().for_each(|(_, said)| said.clear());
            }
        }
        if git != arks {
            wrong += &format!("{case:?}\n git {git:#?}\narks {arks:#?}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
