//! `am` and `rebase` beside `.git/index.lock` of another command: `HEAD`, the index and the files
//! stay as they are, and the same command goes on when the lock is gone.
//!
//! Git behaviour: git-am(1) <https://git-scm.com/docs/git-am> and git-rebase(1)
//! <https://git-scm.com/docs/git-rebase>, measured with git 2.43.0 and 2.56.1.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// `topic` changes `a` and adds `n`; `main` has another `a`. The patches of `topic` are in `.git/p`.
const SETUP: &str = "set -e; $P init -q -b main .; echo 1 > a; $P add a; $P commit -qm one
$P checkout -q -b topic; echo t > a; $P commit -qam t; echo n > n; $P add n; $P commit -qm n
$P format-patch -q -2 -o .git/p; $P checkout -q main; echo 2 > a; $P commit -qam two";

const STATE: &str = "$P rev-parse HEAD; $P ls-files -s; $P status --porcelain; cat a n";

/// What comes before, the command, and the status that it ends with beside the lock.
const ROWS: &[(&str, &str, &[i32])] = &[
    ("", "am .git/p/0002-n.patch", &[128]),
    ("", "am -3 .git/p/0002-n.patch", &[128]),
    (STOPPED_AM, "am --skip", &[128]),
    (STOPPED_AM, "am --abort", &[128]),
    (STOPPED_AM, "am --continue", &[128]),
    // git 2.43.0 ends the first of them with 128.
    ("$P checkout -q topic", "rebase --apply main", &[1, 128]),
    ("$P checkout -q topic", "rebase main", &[1]),
    ("$P checkout -q topic", "rebase main topic", &[1]),
    ("$P checkout -q main", "rebase main topic", &[1]),
    ("$P checkout -q main", "rebase main main", &[1]),
    (STOPPED_REBASE, "rebase --continue", &[1]),
    (STOPPED_APPLY, "rebase --continue", &[1]),
    (STOPPED_REBASE, "rebase --skip", &[128]),
    (STOPPED_REBASE, "rebase --abort", &[128]),
    (STOPPED_EDIT, "rebase --continue", &[1]),
    (STOPPED_BEFORE_PICK, "rebase --continue", &[1]),
    (STAGED_EDIT, "rebase --continue", &[1]),
    (STOPPED_SQUASH, "rebase --continue", &[1]),
];

const STOPPED_AM: &str = "echo mine > n; $P am .git/p/0002-n.patch; echo n > n; $P add n";
const STOPPED_REBASE: &str = "$P checkout -q topic; $P rebase main; echo r > a; $P add a";
const STOPPED_APPLY: &str = "$P checkout -q topic; $P rebase --apply main; echo r > a; $P add a";
const STOPPED_EDIT: &str =
    "$P checkout -q topic; GIT_SEQUENCE_EDITOR='sed -i.x 1s/pick/edit/' $P rebase -i HEAD~2";
const STOPPED_BEFORE_PICK: &str = "$P checkout -q topic; echo m > m; $P add m; $P commit -qm m
GIT_SEQUENCE_EDITOR='sed -i.x -e 1d -e 2s/pick/edit/' $P rebase -i main";
const STAGED_EDIT: &str = "$P checkout -q topic
GIT_SEQUENCE_EDITOR='sed -i.x 1s/pick/edit/' $P rebase -i HEAD~2; echo r > a; $P add a";
const STOPPED_SQUASH: &str = "$P checkout -q topic; echo 5 > a; $P commit -qam five
GIT_SEQUENCE_EDITOR='sed -i.x -e 2d -e 3s/pick/squash/' $P rebase -i main
echo r > a; $P add a; $P rebase --continue; echo q > a; $P add a";

fn sh(dir: &Path, script: &str) -> (Option<i32>, String, String) {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", env!("CARGO_BIN_EXE_arks"))
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

#[test]
fn nothing_moves_and_the_command_can_be_repeated() {
    for (before, command, statuses) in ROWS {
        let what = format!("{before}; {command}");
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (code, _, error) = sh(dir, SETUP);
        assert_eq!(code, Some(0), "{error}");
        sh(dir, before);
        let state = sh(dir, STATE).1;
        let locked = format!("> .git/index.lock; $P {command}");
        let (code, _, error) = sh(dir, &locked);
        assert!(
            statuses.contains(&code.unwrap()),
            "{what}: {code:?}, {error}"
        );
        assert!(dir.join(".git/index.lock").exists(), "{what}");
        std::fs::remove_file(dir.join(".git/index.lock")).unwrap();
        assert_eq!(sh(dir, STATE).1, state, "{what}: {error}");
        // The next commit takes nothing back.
        if before.is_empty() {
            sh(dir, "$P commit -q --allow-empty -m next");
            assert_eq!(sh(dir, "$P diff --stat HEAD~1 HEAD").1, "", "{what}");
        } else if command.contains("--") {
            let (code, _, error) = sh(dir, &format!("$P {command}"));
            // The patch of `a` stops again; everything else goes through.
            let stops = command.contains("--apply") || command.contains("--skip");
            assert!(stops || code == Some(0), "{what}, again: {error}");
        }
    }
}

/// `am` stops before the first mail is read, whatever the mail does, and nothing is written.
#[test]
fn am_does_not_begin() {
    const BEFORE: &str =
        "set -e; $P init -q -b main .; seq 9 > a; echo g > g; echo '*.log' > .gitignore
$P add .; $P commit -qm one; $P checkout -q -b topic";
    // The change of the mail, that of `main`, and the option.
    let one_line = "sed -i.log 's/^1$/one/' a";
    let conflict = "sed -i.log 's/^9$/t/' a";
    let ours = "sed -i.log -e 's/^9$/nine/' -e 's/^8$/eight/' a; $P commit -qam ours";
    let in_the_way = "sed -i.log 's/^9$/nine/' a; $P commit -qam ours; mkdir n; echo i > n/i.log";
    let rows = [
        ("echo x >> a", "", ""),
        ("$P rm -q g", "", ""),
        ("chmod +x g", "", ""),
        ("echo n > n; $P add n", "echo 2 > g; $P add g", ""),
        (one_line, ours, "-3"),
        (conflict, ours, "-3"),
        (
            "sed -i.log 's/^1$/one/' a; echo n > n; $P add n",
            in_the_way,
            "-3",
        ),
        (conflict, ours, "--reject"),
    ];
    let state =
        "$P rev-parse HEAD; $P ls-files -s; $P status --porcelain --ignored; ls . n; cat a g";
    for (theirs, ours, option) in rows {
        let what = format!("{theirs}; {ours}; am {option}");
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let make = format!(
            "{BEFORE}; {theirs}; $P commit -qam p; $P format-patch -q main -o .git/p
$P checkout -q main; {ours}"
        );
        let (code, _, error) = sh(dir, &make);
        assert_eq!(code, Some(0), "{what}: {error}");
        let hook = "printf '#!/bin/sh\n> .git/ran\n' > .git/hooks/applypatch-msg
chmod +x .git/hooks/applypatch-msg";
        sh(dir, &format!("mkdir -p .git/hooks; {hook}"));
        let before = sh(dir, state).1;
        let command = format!("> .git/index.lock; $P am {option} .git/p/*");
        let (code, out, error) = sh(dir, &command);
        assert_eq!((code, out.as_str()), (Some(128), ""), "{what}: {error}");
        let last = "fatal: unable to write index file\n";
        assert!(error.ends_with(last), "{what}: {error}");
        assert!(!dir.join(".git/ran").exists(), "{what}: a hook ran");
        std::fs::remove_file(dir.join(".git/index.lock")).unwrap();
        assert_eq!(sh(dir, state).1, before, "{what}");
        let (code, _, error) = sh(dir, "$P am --continue");
        assert_eq!(code, Some(128), "{what}: {error}");
        assert!(error.contains("final-commit does not exist"), "{error}");
        // What was staged goes with `--abort`.
        let (code, _, error) = sh(
            dir,
            "echo s > g; $P add g; $P am --abort; $P diff HEAD --quiet",
        );
        assert_eq!(code, Some(0), "{what}: {error}");
        assert!(!dir.join(".git/rebase-apply").exists(), "{what}");
    }
}

/// A lock that comes between two mails: the first is committed, the second waits.
#[test]
fn am_stops_between_two_mails() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    assert_eq!(sh(dir, SETUP).0, Some(0));
    let two = "$P checkout -q -b two topic; echo m > m; $P add m; $P commit -qm m
$P format-patch -q -2 -o .git/two; $P checkout -q main; mkdir -p .git/hooks
printf '#!/bin/sh\n> .git/index.lock\n' > .git/hooks/post-applypatch
chmod +x .git/hooks/post-applypatch; $P am .git/two/*";
    let (code, out, error) = sh(dir, two);
    let said = "Applying: n\nApplying: m\n";
    assert_eq!((code, out.as_str()), (Some(128), said), "{error}");
    let left = "rm .git/index.lock .git/hooks/post-applypatch; $P log -1 --format=%s; $P status -s";
    assert_eq!(sh(dir, left).1, "n\n");
    let (code, _, error) = sh(dir, "$P am --skip");
    assert_eq!(code, Some(0), "{error}");
    assert_eq!(sh(dir, "$P log -1 --format=%s; $P status -s").1, "n\n");
}
