//! `git am` when `HEAD` moved after a patch did not apply.
//!
//! `--abort` goes back only from where `am` left `HEAD`: another branch, or
//! commits made by hand, stay. Git behaviour:
//! <https://git-scm.com/docs/git-am#Documentation/git-am.txt---abort>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `mid` conflicts in `a` at its second, fourth and fifth commit.
const SETUP: &str = "set -e; git init -q -b main .
s() { echo $1 > $1; git add $1; git commit -qm $1; }
c() { echo $1 > a; git commit -qam conf-$1; }
echo 1 > a; echo e > e; git add a e; git commit -qm base
git checkout -q -b mid; s m1; c 2; s m3; c 7; c 8; s m6
git checkout -q -b other main; s own; s work
git checkout -q main; s r1; echo 3 > a; git commit -qam three; git branch same
git format-patch -q --stdout main..mid > .git/all";

/// The patches, by the commits they are made of.
const LISTS: &[&str] = &[
    "main..mid",
    "mid~5..mid",
    "main..mid~4",
    "mid~5..mid~4",
    "mid~3..mid",
];

/// What the user does before the next command. `edit` is made after it.
const MOVES: &[&str] = &[
    ":",
    "echo 4 > a; git add a",
    "echo 4 > a; git add a; $P checkout -q other",
    "$P checkout -q -f other",
    "echo 3 > a; git add a; $P checkout -q same",
    "$P checkout -q -f same",
    "$P checkout -q -f -b new",
    "$P checkout -q -f --detach",
    "echo 4 > a; git add a; $P commit -qm mine",
    "echo 4 > a; git add a; $P commit -qm mine; echo 5 > a; $P commit -qam more",
    "$P reset -q --hard",
    "$P reset -q --hard HEAD~1",
    "$P reset -q",
    "$P checkout -q -f other; echo n > n; git add n",
    "git update-ref HEAD HEAD~1",
    "$P checkout -q -f other; git merge -q same; $P reset -q; $P checkout -q main",
];

const STATE: &str = "git symbolic-ref -q HEAD || echo detached; git log --format=%s -12
for b in main same other; do echo $b; git log --format=%s -12 $b; done
git ls-files -s; git status --porcelain --untracked-files=no; cat a e
ls .git | grep -E '^MERGE_|^rebase-apply'; cat .git/rebase-apply/next
git rev-parse HEAD | cmp -s - .git/rebase-apply/abort-safety || echo not at HEAD";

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
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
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

/// A stop, a move, an edit in `e`, then the commands `ends`: the status of each,
/// whether the last one warned, and what is there.
fn run(program: &str, list: &str, moved: &str, ends: &str) -> (Vec<Option<i32>>, bool, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(dir, program, SETUP);
    assert_eq!(code, Some(0), "{err}");
    let start = format!("git format-patch -q --stdout {list} > .git/p; $P am -q .git/p");
    let (code, _, err) = sh(dir, program, &start);
    assert_eq!(code, Some(128), "{list} stops: {err}");
    let (code, _, err) = sh(dir, program, &format!("{moved}\necho mine >> e"));
    assert_eq!(code, Some(0), "{moved}: {err}");
    let (mut codes, mut warned) = (Vec::new(), false);
    for end in ends.split(' ') {
        let (code, _, err) = sh(dir, program, &format!("$P am {end}"));
        codes.push(code);
        warned = err.contains("You seem to have moved HEAD since the last 'am' failure.");
    }
    (codes, warned, sh(dir, program, STATE).1)
}

fn compare(ends: &str) {
    if !stock_git() {
        return;
    }
    let mut wrong = String::new();
    for list in LISTS {
        for moved in MOVES {
            let (git, arks) = (run("git", list, moved, ends), run(ARKS, list, moved, ends));
            if git != arks {
                wrong += &format!("== {list}; {moved}; {ends}\ngit {git:#?}\narks {arks:#?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn abort_as_git() {
    compare("--abort");
}

#[test]
fn quit_as_git() {
    compare("--quit");
}

/// A `--continue` that is refused, as after a commit by hand, does not note where
/// `HEAD` is now; one that stops at the next patch does.
#[test]
fn continue_as_git() {
    compare("--continue");
}

/// `--skip` and `--continue` go on where `HEAD` is now, and `--abort` after them
/// goes back from there.
#[test]
fn abort_after_the_next_stop_as_git() {
    compare("--skip --abort");
    compare("--continue --abort");
}

/// Without git: the tips of the branches and the edit after `--abort`.
#[test]
fn abort_keeps_the_branch_the_user_went_to() {
    for (moved, tip) in [
        ("$P checkout -q -f other", "work"),
        ("echo 4 > a; git add a; $P commit -qm mine", "mine"),
        ("$P reset -q --hard HEAD~1", "three"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let script = format!(
            "{}\n$P am -q .git/all && exit 9
{moved}; echo mine >> e; $P am --abort || exit 8
$P log --format=%s -1; $P log --format=%s -1 other; $P log --format=%s -1 same; tail -n 1 e; ls .git/rebase-apply",
            SETUP
        )
        .replace("git ", "$P ");
        let (_, out, err) = sh(dir, ARKS, &script);
        let said: Vec<&str> = out.lines().rev().take(4).collect();
        assert_eq!(said, ["mine", "three", "work", tip], "{moved}: {out}{err}");
        assert!(err.contains("Not rewinding to ORIG_HEAD"), "{err}");
    }
}

/// Without an `ORIG_HEAD` that can be read, git takes the branch and all its files away,
/// or `HEAD` itself when it is detached. An edit that is not staged refuses that.
#[test]
fn abort_without_an_orig_head_as_git() {
    if !stock_git() {
        return;
    }
    const AFTER: &str =
        "git symbolic-ref HEAD; git for-each-ref --format='%(refname) %(objectname)'
git ls-files -s; git status --porcelain; ls; cat a e; cat .git/rebase-apply/next
ls .git .git/logs .git/logs/refs/heads; git log --format=%s other; grep ' 0000000' .git/logs/HEAD | cut -d' ' -f1,2,7-";
    for start in ["main", "--detach"] {
        for orig in [
            "rm .git/ORIG_HEAD",
            "echo junk > .git/ORIG_HEAD",
            ": > .git/ORIG_HEAD",
            "echo 'ref: refs/heads/none' > .git/ORIG_HEAD",
            "echo 'ref: refs/heads/other' > .git/ORIG_HEAD",
            "git pack-refs --all; rm .git/ORIG_HEAD",
        ] {
            for work in [
                ":",
                "echo mine > e",
                "echo mine > e; git add e",
                "echo mine > a",
                "echo u > u; echo n > n; git add n",
                "rm e",
            ] {
                let run = |program: &str| {
                    let tmp = tempfile::tempdir().unwrap();
                    let dir = tmp.path();
                    let script = format!(
                        "{SETUP}\ngit checkout -q {start}; $P am -q .git/all && exit 9\n{orig}; {work}"
                    );
                    let (code, _, err) = sh(dir, program, &script);
                    assert_eq!(code, Some(0), "{err}");
                    let (code, _, err) = sh(dir, program, "$P am --abort");
                    let after = sh(dir, "git", AFTER).1;
                    // By hand, as the user has to.
                    let again = "[ -e .git/HEAD ] && exit\necho ref: refs/heads/main > .git/HEAD; $P status -s; $P checkout -q -f && cat a";
                    (code, err, after, sh(dir, program, again).1)
                };
                assert_eq!(run("git"), run(ARKS), "{start}; {orig}; {work}");
            }
        }
    }
}

/// An `ORIG_HEAD` that is no commit is refused, and the patches still wait: the
/// next `--abort` succeeds once it is put right.
#[test]
fn abort_refuses_an_orig_head_that_is_no_commit_as_git() {
    if !stock_git() {
        return;
    }
    let origs = [
        "git hash-object -w a > .git/ORIG_HEAD",
        "echo 1111111111111111111111111111111111111111 > .git/ORIG_HEAD",
        "git tag -a -m t t same; git rev-parse t > .git/ORIG_HEAD",
        "git tag -a -m t t other; git rev-parse t > .git/ORIG_HEAD",
        "git checkout -q --detach; git tag -a -m t t other; git rev-parse t > .git/ORIG_HEAD",
        "git tag -a -m t t $(git hash-object -w a); git rev-parse t > .git/ORIG_HEAD",
    ];
    for orig in origs {
        let end = |program: &str| {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let script = format!("{SETUP}\n$P am -q .git/all && exit 9\n{orig}; echo mine >> e");
            sh(dir, program, &script.replace("set -e;", ""));
            let (code, _, err) = sh(dir, program, "$P am --abort");
            assert_eq!(code, Some(128), "{program}; {orig}: {err}");
            // The text for a tag is another one in newer versions of git.
            let lines: Vec<String> = err.lines().map(str::to_string).collect();
            let first = lines[0].split(": ").take(2).collect::<Vec<_>>().join(": ");
            let refused = sh(dir, "git", STATE).1;
            assert!(
                refused.contains("rebase-apply"),
                "{program}; {orig}: {refused}"
            );
            let again = sh(
                dir,
                program,
                "git rev-parse same > .git/ORIG_HEAD; $P am --abort",
            );
            assert_eq!(again.0, Some(0), "{program}; {orig}: {}", again.2);
            (first, lines.len(), refused, sh(dir, "git", STATE).1)
        };
        assert_eq!(end("git"), end(ARKS), "{orig}");
    }
}

/// The patches that git's `am` has begun.
#[test]
fn abort_of_an_am_of_git_as_git() {
    if !stock_git() {
        return;
    }
    let ways = [
        ":",
        "git reset -q --hard",
        "git checkout -q -f other",
        "echo 4 > a; git add a; git commit -qm mine",
    ];
    for way in ways {
        let end = |program: &str| {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let script = format!("{SETUP}\ngit am -q .git/all && exit 9\n{way}; echo mine >> e");
            sh(dir, "git", &script.replace("set -e;", ""));
            let (code, _, err) = sh(dir, program, "$P am --abort");
            (code, err.contains("moved HEAD"), sh(dir, "git", STATE).1)
        };
        assert_eq!(end("git"), end(ARKS), "{way}");
    }
}
