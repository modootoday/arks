//! `--abort`, `reset --merge` and `reset --keep` where the user put a file in
//! the place of a directory, deleted a file, or made an edit that the times of
//! the file do not show.
//!
//! Git behaviour: git-reset(1) <https://git-scm.com/docs/git-reset>, and for the
//! times <https://git-scm.com/docs/racy-git>. `matches_stock_git` runs every
//! case with stock git as well; the table holds what git 2.43.0 does.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// `other` deletes `gone/x` and `deep/e/x`, changes `b` and `d/x`, and adds
/// `new/x`; `a` and `c/x` conflict; nobody touches `keep/x`.
/// With `core.ignorecase`, as on macOS, `reset --keep` of git gives up a staged file.
const SETUP: &str = "set -e; git init -q -b main .; git config core.autocrlf false
git config core.ignorecase false
mkdir c d gone deep deep/e keep; for f in a b c/x d/x gone/x deep/e/x keep/x; do echo 1 > $f; done
git add .; git commit -qm base
git checkout -q -b other; for f in a b c/x d/x; do echo 2 > $f; done; mkdir new; echo 2 > new/x
git rm -q gone/x deep/e/x; git add .; git commit -qm other
git checkout -q main; echo 3 > a; echo 3 > c/x; git commit -qam main";

const OPERATIONS: &[(&str, &str)] = &[
    ("$P merge other", "$P merge --abort"),
    ("git merge other", "$P merge --abort"),
    ("git merge other", "$P reset --merge"),
    ("$P cherry-pick other", "$P cherry-pick --abort"),
    ("git checkout -q other", "$P reset --keep main"),
    ("$P rebase other", "$P rebase --abort"),
];

/// Same size and time as before; the index is as old as the file.
const HIDDEN: &str = "git config core.trustctime false; touch -r b .git/time; echo 9 > b
touch -r .git/time b; touch -r .git/time .git/index";

/// What the user does after the stop. Then who refuses: `m` the merge-like
/// commands, `k` `reset --keep`, `r` `rebase --abort`.
const EDITS: &[(&str, &str)] = &[
    ("rm -rf gone; echo mine > gone", "mkr"),
    (
        "rm -rf gone; echo mine > gone; echo /gone >> .git/info/exclude",
        "",
    ),
    ("rm -rf gone; echo mine > gone; git add gone", "k"),
    (
        "rm -rf gone; echo mine > gone; git add gone; echo more >> gone",
        "mk",
    ),
    ("rm -rf deep; echo mine > deep", "mkr"),
    ("rm -rf deep; mkdir deep; echo mine > deep/e", "mkr"),
    ("rm -r d; echo mine > d", "mk"),
    ("rm -r d; echo mine > d; echo /d >> .git/info/exclude", "mk"),
    ("git rm -rqf --cached d; rm -r d; echo mine > d", "mkr"),
    ("rm -r new; echo mine > new", "mk"),
    ("rm -r c; echo mine > c", "k"),
    ("rm -r keep; echo mine > keep", ""),
    ("rm -r d", ""),
    ("rm b", ""),
    ("rm -r new", ""),
    ("echo 9 > b", "mk"),
    (HIDDEN, "mk"),
];

const STATE: &str = "find . -name .git -prune -o -type f -print | sort | while read -r f; do echo \"$f $(cat $f)\"; done
git ls-files -s; git log --format=%s
ls -d .git/rebase-merge .git/MERGE_HEAD .git/CHERRY_PICK_HEAD 2> /dev/null";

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
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

struct Outcome {
    code: Option<i32>,
    said: String,
    before: String,
    after: String,
}

fn run(program: &str, (start, end): (&str, &str), edit: &str) -> Outcome {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, said) = sh(dir, program, SETUP);
    assert_eq!(code, Some(0), "{said}");
    sh(dir, program, start);
    // An index written by arks has no times for a merged file.
    let (code, said) = sh(dir, program, &format!("set -e; {edit}"));
    assert_eq!(code, Some(0), "{edit}: {said}");
    // `reset` does not end the merge yet, as git does.
    let state = if end.contains("reset") {
        STATE.replace(" .git/MERGE_HEAD", "")
    } else {
        STATE.to_string()
    };
    let before = sh(dir, program, &state).1;
    let (code, said) = sh(dir, program, end);
    let after = sh(dir, program, &state).1;
    Outcome {
        code,
        said,
        before,
        after,
    }
}

fn stock_git() -> bool {
    let found = Command::new("git").arg("--version").output().is_ok();
    if !found {
        eprintln!("stock git not installed; skipped");
    }
    found
}

fn cases(check: impl Fn(&str, (&str, &str), &str, bool) -> Option<String> + Sync) -> String {
    std::thread::scope(|s| {
        let all: Vec<_> = OPERATIONS
            .iter()
            .map(|&op| {
                let check = &check;
                s.spawn(move || {
                    let kind = match op.1 {
                        end if end.contains("--keep") => 'k',
                        end if end.contains("rebase") => 'r',
                        _ => 'm',
                    };
                    let wrong = EDITS.iter().filter_map(|&(edit, who)| {
                        let what = format!("{}, {edit}, {}", op.0, op.1);
                        check(&what, op, edit, who.contains(kind))
                    });
                    wrong.collect::<String>()
                })
            })
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

/// A refusal has changed nothing; otherwise the end has done its work.
#[test]
fn refuses_before_anything_is_changed() {
    if !stock_git() {
        return;
    }
    let wrong = cases(|what, op, edit, refused| {
        let arks = run(ARKS, op, edit);
        let right = if refused {
            arks.code == Some(128) && arks.before == arks.after
        } else {
            arks.code == Some(0)
        };
        (!right).then(|| format!("==== {what}: {:?} {}{}", arks.code, arks.said, arks.after))
    });
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn matches_stock_git() {
    if !stock_git() {
        return;
    }
    let wrong = cases(|what, op, edit, _| {
        let (git, arks) = (run("git", op, edit), run(ARKS, op, edit));
        let same = (&git.code, &git.said, &git.after) == (&arks.code, &arks.said, &arks.after);
        (!same).then(|| {
            format!(
                "==== {what}\n git {:?} {}{}arks {:?} {}{}",
                git.code, git.said, git.after, arks.code, arks.said, arks.after
            )
        })
    });
    assert!(wrong.is_empty(), "{wrong}");
}
