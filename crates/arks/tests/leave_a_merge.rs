//! `switch`, `checkout` and `stash` while a merge or another operation waits.
//!
//! Git behaviour: git-switch(1) refuses, git-checkout(1) and git-stash(1) end a
//! merge, cherry-pick or revert <https://git-scm.com/docs/git-switch>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// `side` conflicts with `main` in `a`, `clean` adds a file, `old` is behind.
const SETUP: &str =
    "set -e; git init -q -b main .; echo 1 > a; echo e > e; git add a e; git commit -qm base
git branch old; git checkout -q -b side; echo 2 > a; git commit -qam side
git checkout -q -b clean main; echo z > z; git add z; git commit -qm clean
git checkout -q main; echo 3 > a; git commit -qam three; echo 4 > a; git commit -qam four";

const STARTS: &[&str] = &[
    "git merge side",
    "git merge side; echo 5 > a; git add a",
    "git merge --no-commit clean",
    "echo mine >> e; $P merge --autostash side",
    "echo mine >> e; $P merge --autostash --no-commit clean",
    "echo mine >> e; $P merge --autostash --squash clean",
    "git merge --squash side",
    "git cherry-pick side",
    "git revert --no-edit HEAD~1",
    "git cherry-pick side; echo 5 > a; git add a",
    "git revert --no-edit HEAD~1; echo 5 > a; git add a",
    "git revert --no-commit HEAD",
    "git rebase side",
    "git rebase --apply side",
    "git format-patch -q -1 side --stdout > .git/p; git am -q .git/p",
    "git format-patch -q -1 side --stdout > .git/p; git am -q -3 .git/p",
    "git bisect start",
    "git cherry-pick side; git cherry-pick --quit",
    "git cherry-pick side clean; echo 5 > a; git add a; git commit -qm five",
    "git revert --no-edit HEAD~1 HEAD; echo 5 > a; git add a; git commit -qm five",
];

const LEAVES: &[&str] = &[
    "$P checkout -f",
    "$P checkout -q -f old",
    "$P checkout -f main",
    "$P checkout -f -b new",
    "$P checkout -f --orphan new",
    "$P checkout",
    "$P checkout main",
    "$P checkout -b new",
    "$P checkout -B new old",
    "$P checkout -B new",
    "$P checkout -q -b new",
    "$P checkout --no-guess -b new",
    "$P checkout --orphan new",
    "$P checkout -b old",
    "$P checkout old",
    "$P checkout --ignore-other-worktrees old",
    "$P checkout --detach",
    "$P checkout old -- e",
    "$P checkout old -- a",
    "$P checkout -- e",
    "$P switch -m old",
    "$P switch -f old",
    "$P switch --detach old",
    "$P switch --ignore-other-worktrees old",
    "$P switch old",
    "$P switch -q --discard-changes old",
    "$P switch --discard-changes main",
    "$P switch main",
    "$P switch -q main",
    "$P switch -c new",
    "$P switch -C old",
    "$P switch -f -C new",
    "$P switch --discard-changes -c new",
    "$P switch -m -c new",
    "$P switch --orphan new",
    "$P switch --detach",
    "$P switch -f --detach",
    "$P switch none",
    "$P reset -q --soft",
    "$P reset -q --soft HEAD~1",
    "$P stash",
    "$P stash -q -k",
    "$P stash -u",
    "$P stash -- a",
    "$P stash -- a z",
];

const STATE: &str = "cat a e; git branch --show-current; git stash list; git ls-files -s
ls .git | grep -E 'MERGE_|SQUASH|_HEAD|rebase' | grep -v ORIG
echo n > n; git add n; git commit -qm next; git log -1 --format='%s: %p'";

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
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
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

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The words are those of git 2.43. Next to another git only exit status and
/// state count.
fn same_words() -> bool {
    let out = Command::new("git").arg("--version").output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(" 2.43."))
}

fn stock_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

/// What `leave` says, and what is there after it and the next commit.
fn run(program: &str, start: &str, leave: &str) -> (Said, Said) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(dir, program, SETUP);
    assert_eq!(code, Some(0), "{err}");
    sh(dir, program, start);
    (sh(dir, program, leave), sh(dir, program, STATE))
}

#[test]
fn matches_stock_git() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let compare = |start: &str| {
        let mut wrong = String::new();
        for leave in LEAVES {
            let (mut git, mut arks) = (run("git", start, leave), run(ARKS, start, leave));
            // The same path, in the words of the present directory.
            for said in [&mut git.0.2, &mut arks.0.2] {
                *said = said.replace(":(,prefix:0)", "").replace(":(prefix:0)", "");
            }
            // `checkout` of the present branch does not list the changes, and
            // nothing says which commit a detached HEAD was at.
            if git.0.0 == Some(0) {
                for said in [&mut git.0, &mut arks.0] {
                    said.1.clear();
                    said.2 = said
                        .2
                        .lines()
                        .filter(|l| !l.starts_with("Previous HEAD"))
                        .collect();
                }
            }
            if !same_words() {
                git.0.2.clear();
                arks.0.2.clear();
            }
            if git != arks {
                wrong += &format!("==== {start}, {leave}\n git {git:?}\narks {arks:?}\n");
            }
        }
        wrong
    };
    let wrong: String = std::thread::scope(|s| {
        let all: Vec<_> = STARTS.iter().map(|x| s.spawn(|| compare(x))).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(wrong.is_empty(), "{wrong}");
}

/// The commit after a merge that was given up has one parent, and the edits
/// that waited for the merge are in the stash.
#[test]
fn the_next_commit_is_not_a_merge() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let start = "echo mine >> e; $P merge --autostash --no-commit clean";
    for leave in ["$P checkout -f", "$P checkout -f old", "$P stash"] {
        let (_, (_, state, _)) = run(ARKS, start, leave);
        let last = state.lines().last().unwrap_or_default();
        assert_eq!(last.split(' ').count(), 2, "{leave}: {state}");
        assert!(state.contains("stash@{0}: autostash"), "{leave}: {state}");
    }
    let (said, (_, state, _)) = run(ARKS, start, "$P switch --discard-changes old");
    assert_eq!(said.0, Some(128), "{said:?}");
    assert!(state.contains("MERGE_AUTOSTASH"), "{state}");
}

/// `stash --staged` ends a merge or revert, but not with a path, and `stash -p` does not.
#[test]
fn stash_of_the_index_ends_a_merge() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for start in [
        "git merge --no-commit clean",
        "git merge --squash clean",
        "git cherry-pick --no-commit clean",
        "git revert --no-commit HEAD",
        "echo mine >> e; $P merge --autostash --no-commit clean",
    ] {
        for leave in [
            "$P stash --staged",
            "$P stash --staged -m text",
            "$P stash --staged -- a",
            "$P stash --staged -- z || true",
            "$P stash -p || true",
        ] {
            let (git, arks) = (run("git", start, leave), run(ARKS, start, leave));
            assert_eq!(git.0.0, arks.0.0, "{start}, {leave}: {:?}", arks.0);
            assert_eq!(git.1, arks.1, "{start}, {leave}");
        }
    }
}
