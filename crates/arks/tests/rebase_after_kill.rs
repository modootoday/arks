//! `rebase` whose process was killed while it ran a step.
//!
//! As in git the step is in `done` and not on the list any more: `--continue` does not
//! run it again. What it had staged is the user's, and `commit` finds its message and
//! its author. Git behaviour: <https://git-scm.com/docs/git-rebase>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `topic` has one, two and three. While `.git/armed` is there, the program that signs
/// kills `rebase` at its second commit, and the process that makes it if that is another one.
const SETUP: &str = "set -e; git init -q -b main .
c() { echo $1 > $1; git add $1; git commit -qm $1; }
c base; git checkout -q -b topic; c one
echo two > two; git add two; git commit -qm two --author='A <a@example.invalid>' --date='1600000000 +0000'
c three; git checkout -q main; c ours; git checkout -q topic
cat > .git/sign <<'X'
#!/bin/sh
cat > /dev/null
[ -e .git/armed ] && echo >> .git/armed && [ $(wc -l < .git/armed) -eq 2 ] && rm .git/armed && kill -9 $(cat .git/pid) $PPID
echo '-----BEGIN PGP SIGNATURE-----'; echo x; echo '-----END PGP SIGNATURE-----'
echo >&2; echo '[GNUPG:] SIG_CREATED ' >&2
X
chmod +x .git/sign; git config user.signingKey n; git config gpg.program \"$PWD/.git/sign\"; : > .git/armed";

const STATE: &str = "git symbolic-ref -q HEAD || echo detached
git log --format='%an %at %s%n%b' -9 | sed 's/^n 17[0-9]* /n now /'; git log --format=%s topic
git status --porcelain; ls; ls .git | grep -E '^(CHERRY_PICK|REBASE)_HEAD|^MERGE_MSG|^rebase'
sed -e '/^#/d' -e 's/ # / /' -e 's/ [0-9a-f]* / /' .git/rebase-merge/git-rebase-todo .git/rebase-merge/done";

/// Exit status, standard output and standard error.
type Said = (Option<i32>, String, String);

fn sh(dir: &Path, program: &str, script: &str) -> Said {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn stock_git() -> bool {
    let there = Command::new("git").arg("--version").output().is_ok();
    if !there {
        eprintln!("stock git not installed; skipped");
    }
    there
}

/// `two` is run as `step` and killed. Then `ends`: what is there after the kill, and the
/// exit status and what is there after each.
fn killed(program: &str, step: &str, ends: &str) -> Vec<(Option<i32>, String)> {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(dir, "git", SETUP);
    assert_eq!(code, Some(0), "{err}");
    let start = format!(
        "export GIT_SEQUENCE_EDITOR=\"sed -i.bak -e '2s/^pick/{step}/'\"
sh -c 'echo $$ > .git/pid; exec $P rebase -i -S main'; test ! -e .git/armed"
    );
    let (code, out, err) = sh(dir, program, &start);
    assert_eq!(code, Some(0), "{program} {step} is killed: {out}{err}");
    let mut seen = vec![(None, sh(dir, "git", STATE).1)];
    for end in ends.split("; ") {
        let (code, ..) = sh(dir, program, end);
        seen.push((code, sh(dir, "git", STATE).1));
    }
    seen
}

const CONTINUE: &str = "$P rebase --continue";

/// Before the commit: the result of the step is staged.
#[test]
fn a_kill_before_the_commit_as_git() {
    if !stock_git() {
        return;
    }
    for step in ["pick", "edit", "reword", "squash", "fixup"] {
        for ends in [
            "$P rebase --continue; $P rebase --continue",
            "$P reset -q --hard; $P rebase --continue",
            "$P rebase --skip",
            "$P rebase --abort",
            "$P rebase --quit",
            "GIT_SEQUENCE_EDITOR=true $P rebase --edit-todo; $P rebase --continue",
            "GIT_SEQUENCE_EDITOR=false $P rebase --edit-todo; $P rebase --skip",
            "$P commit -q; $P rebase --continue",
            "$P commit -qm own; $P rebase --continue",
        ] {
            // The commit by hand has the author of the user in arks still.
            let mut git = killed("git", step, ends);
            if ends.contains("commit") {
                for seen in &mut git {
                    seen.1 = seen.1.replace("A 1600000000 ", "n now ");
                }
            }
            assert_eq!(git, killed(ARKS, step, ends), "{step}; {ends}");
        }
    }
}

/// The same with fixed values, for a run without git.
#[test]
fn the_killed_step_is_left_out() {
    let ends = format!("{CONTINUE}; $P reset -q --hard; {CONTINUE}");
    let seen = killed(ARKS, "pick", &ends);
    let codes: Vec<_> = seen.iter().skip(1).map(|s| s.0).collect();
    assert_eq!(codes, [Some(1), Some(0), Some(0)]);
    assert!(seen[1].1.contains("\nA  two\n"), "{}", seen[1].1);
    let log = &seen[3].1;
    assert!(log.starts_with("refs/heads/topic\n"), "{log}");
    let (made, _) = log.split_once("ours").unwrap();
    assert!(made.contains("three") && !made.contains("two"), "{log}");

    let seen = killed(ARKS, "pick", &format!("$P commit -q; {CONTINUE}"));
    assert_eq!((seen[1].0, seen[2].0), (Some(0), Some(0)));
    assert!(seen[2].1.contains(" two\n\nn now one\n"), "{}", seen[2].1);
}

/// An older arks noted the running step in a file. The note is not read, and goes with
/// the other files of the rebase.
#[test]
fn a_note_of_an_older_arks_is_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    sh(dir, "git", SETUP);
    let script = "rm .git/armed
GIT_SEQUENCE_EDITOR=\"sed -i.bak -e '2s/.*/break/'\" $P rebase -i main || exit 9
echo \"1 pick $($P rev-parse topic~1) two\" > .git/rebase-merge/running
$P rebase --continue || exit 8
$P log --format=%s; ls -d .git/rebase-merge";
    let (_, out, err) = sh(dir, ARKS, script);
    assert!(out.ends_with("three\none\nours\nbase\n"), "{out}{err}");
}
