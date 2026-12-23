//! `merge --autostash`: the edits stay out of a merge that stops, and come back
//! or become a stash entry when it ends.
//!
//! Git behaviour: git-merge(1) `--autostash`
//! <https://git-scm.com/docs/git-merge#Documentation/git-merge.txt---autostash>.
//! `matches_stock_git` runs every case with stock git as well.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// `side` conflicts with `main` in `a`, `clean` adds a file, `same` changes the
/// file that the user edited, `other` adds one more. HEAD is on `main`, or before it for `ff`.
const SETUP: &str =
    "set -e; git init -q -b main .; echo 1 > a; echo e > e; git add a e; git commit -qm base
git checkout -q -b clean; echo z > z; git add z; git commit -qm clean
git checkout -q -b same main; echo theirs > e; git commit -qam same
git checkout -q -b other main; echo o > o; git add o; git commit -qm other
git checkout -q -b side main; echo 2 > a; git commit -qam side
git checkout -q -b ff main; git checkout -q main; echo 3 > a; git commit -qam main
[ -z \"$ON\" ] || git checkout -q $ON; echo mine >> e";

const STARTS: &[(&str, &str)] = &[
    ("", "$P merge --autostash side"),
    ("", "$P merge --autostash --no-commit clean"),
    ("", "$P merge --autostash --squash clean"),
    ("", "$P merge --autostash --squash side"),
    ("", "$P merge --autostash clean"),
    ("", "$P merge --autostash same"),
    ("", "git config merge.autostash true; $P merge side"),
    (
        "",
        "git config merge.autostash true; $P merge --no-autostash clean",
    ),
    ("", "echo u > z; $P merge --autostash clean"),
    ("ff", "$P merge --autostash clean"),
    ("ff", "$P merge --autostash --squash clean"),
    ("ff", "$P merge --autostash --no-commit clean"),
    ("", "$P pull -q --no-rebase --autostash . side"),
    ("", "$P pull -q --no-rebase --autostash . clean"),
];

const ENDS: &[&str] = &[
    "true",
    "$P merge --abort",
    "$P merge --quit",
    "$P reset -q --hard",
    "$P reset -q --merge",
    "$P reset -q --keep",
    "$P reset -q --soft",
    "$P reset -q",
    "echo r > a; git add a; $P commit -q -m done",
    "echo r > a; $P commit -q -a -m done",
    "echo r > a; git add a; $P merge --continue",
    "echo other > e; $P merge --abort",
];

const STATE: &str = "cat e; echo \"stash $(git stash list)\"; echo \"committed $(git show HEAD:e)\"
git log --format=%s -2; ls .git | grep -E 'MERGE_(HEAD|AUTOSTASH)'; git status --porcelain";

/// Exit status, standard output and standard error.
type Said = (Option<i32>, String, String);

fn sh(dir: &Path, program: &str, on: &str, script: &str) -> Said {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
        .env("ON", on)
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

/// What the end of the merge says, and what is there after it.
fn run(program: &str, (on, start): (&str, &str), end: &str) -> (Option<i32>, Said, Said) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(dir, program, on, SETUP);
    assert_eq!(code, Some(0), "{err}");
    let started = sh(dir, program, on, start).0;
    let ended = sh(dir, program, on, end);
    (started, ended, sh(dir, program, on, STATE))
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

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The edit is in the file or in the stash, and in no commit that did not ask
/// for all files.
#[test]
fn the_edit_is_never_lost() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for start in STARTS {
        for end in ENDS {
            let (_, _, (_, state, _)) = run(ARKS, *start, end);
            let applied_before = !start.1.contains("side")
                && (start.0 == "ff"
                    || !(start.1.contains("--no-commit") || start.1.contains("--squash")));
            // After a merge that ended, `reset --hard` and a write to the file
            // are what the user wants.
            if applied_before && (end.contains("--hard") || end.contains("> e;")) {
                continue;
            }
            let kept = ["mine", "stash@{0}: autostash", "MERGE_AUTOSTASH"]
                .iter()
                .any(|place| state.contains(place));
            assert!(kept, "{start:?}, {end}: {state}");
        }
    }
}

#[test]
fn matches_stock_git() {
    as_stock_git(STARTS);
}

/// `same` changes the file with the edit, `clean` does not.
#[test]
fn merges_that_change_the_file_as_stock_git() {
    as_stock_git(&[
        ("", "$P merge --autostash clean same"),
        ("", "$P merge --autostash clean other"),
        ("", "git config merge.autostash true; $P merge clean same"),
        ("", "git add e; $P merge --autostash clean other"),
        ("", "$P merge --autostash --no-commit same"),
        ("", "$P merge --autostash --no-commit clean same"),
        ("", "$P merge --autostash --squash clean same"),
        ("", "$P merge --autostash clean side"),
        ("", "$P merge --autostash main clean"),
        ("", "$P merge --autostash --ff-only clean same"),
        ("", "$P pull -q --no-rebase --autostash . clean other"),
    ]);
}

fn as_stock_git(starts: &[(&str, &str)]) {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for start in starts {
        for end in ENDS {
            // `commit` words its refusal over unmerged files differently.
            if start.1.ends_with(" same") && end.contains("git add a; $P commit") {
                continue;
            }
            // `merge --continue` does not know the message of `pull`.
            if start.1.contains("pull") && end.contains("--continue") {
                continue;
            }
            // `reset --keep` leaves in the index what git takes out.
            if start.1.contains("--squash clean") && end.contains("--keep") {
                continue;
            }
            let (mut git, mut arks) = (run("git", *start, end), run(ARKS, *start, end));
            if !same_words() {
                git.1.2.clear();
                arks.1.2.clear();
            }
            // `pull` names the branches one by one.
            let state = &mut arks.2.1;
            *state = state.replace(
                "branch 'clean', branch 'other'",
                "branches 'clean' and 'other'",
            );
            if git != arks {
                wrong += &format!("==== {start:?}, {end}\n git {git:?}\narks {arks:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// `merge --abort` that cannot write the index leaves the merge open, and the edits
/// that waited are named nowhere.
#[test]
fn an_abort_that_is_refused_as_stock_git() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let end = "touch .git/index.lock; $P merge --abort; r=$?; rm .git/index.lock; exit $r";
    for start in [
        "$P merge --autostash --no-commit clean",
        "$P merge --autostash --no-commit same",
        "$P merge --autostash side",
    ] {
        let seen = [run("git", ("", start), end), run(ARKS, ("", start), end)];
        let [git, arks] = seen.map(|(started, said, state)| (started, said.0, state));
        assert_eq!(arks, git, "{start}");
        assert_eq!(arks.1, Some(128), "{start}");
        assert!(!arks.2.1.contains("AUTOSTASH"), "{start}: {arks:?}");
        assert!(arks.2.1.contains("MERGE_HEAD"), "{start}: {arks:?}");
    }
}

/// The second `merge --abort` ends the merge and says nothing of the edits. The name
/// that the merge printed when it began brings them back.
#[test]
fn an_abort_after_a_refused_one_does_not_bring_the_edits_back() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let starts = [
        "$P merge --autostash --no-commit same > out",
        "$P merge --autostash --no-commit clean > out",
    ];
    let refused = [
        "echo other > e; $P merge --abort && exit 9; git checkout -q -f -- e",
        "touch .git/index.lock; $P merge --abort && exit 9; rm .git/index.lock",
    ];
    for (start, first) in [
        (starts[0], refused[0]),
        (starts[0], refused[1]),
        (starts[1], refused[1]),
    ] {
        let end = format!("{first}; $P merge --abort 2>&1; echo \"=> $?\"");
        let seen = [run("git", ("", start), &end), run(ARKS, ("", start), &end)];
        let [git, arks] = seen.map(|(started, said, state)| (started, said.1, state));
        assert_eq!(arks, git, "{start}; {first}");
        assert_eq!(arks.1, "=> 0\n", "{start}; {first}");
        assert!(!arks.2.1.contains("mine"), "{start}; {first}: {arks:?}");
        assert!(arks.2.1.contains("stash \n"), "{start}; {first}: {arks:?}");
        let back = "$P stash store $(sed -n 's/^Created autostash: //p' out); $P stash pop > /dev/null; cat e";
        let end = format!("{first}; $P merge --abort; {back}");
        let (_, said, _) = run(ARKS, ("", start), &end);
        assert_eq!(said.1, "e\nmine\n", "{start}; {first}: {said:?}");
    }
}

/// What is done between a merge that stopped and the next one: nothing, a commit made
/// without `commit`, so that there is nothing to stash, and one made with it.
const BETWEEN: &[&str] = &[
    "echo new > n; git add n",
    "git update-ref HEAD $(git commit-tree -p HEAD -m own $(git write-tree)); git rm -qf --cached n 2> /dev/null; rm -f n",
    "$P commit -q -m own",
];

const SECONDS: &[&str] = &[
    "$P merge --autostash same",
    "$P merge same",
    "$P merge clean",
    "$P merge --autostash --squash same",
    "$P merge --squash same",
    "$P merge --autostash --no-commit same",
    "$P merge --autostash side",
    "$P merge side",
    "$P merge --ff-only same",
    "$P merge --autostash --ff-only same",
    "$P merge main",
    "$P merge --autostash main",
    "$P merge --squash main",
    "$P pull -q --no-rebase . same",
    "$P pull -q --no-rebase --autostash . same",
    "$P pull -q --no-rebase --autostash . main",
    "$P pull -q --rebase . same",
];

/// `MERGE_AUTOSTASH` has room for the edits of one merge. git 2.56 refuses a second one
/// that has edits to set aside; 2.43 drops the first.
fn git_refuses_a_second() -> bool {
    let first = ("", "$P merge --autostash --squash clean");
    run("git", first, "$P merge --autostash same").1.0 == Some(128)
}

/// Another merge while the first one waits.
#[test]
fn a_second_merge_does_not_take_the_place_of_the_first() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let refuses = git_refuses_a_second();
    let mut wrong = String::new();
    for first in [
        "$P merge --autostash --no-commit clean",
        "$P merge --autostash side",
        "$P merge --autostash --squash clean",
    ] {
        for between in BETWEEN {
            for second in SECONDS {
                let end = format!(
                    "{between}; {second}; echo \"=> $?\"; echo $(cat .git/MERGE_AUTOSTASH)"
                );
                let mut arks = run(ARKS, ("", first), &end);
                let state = &arks.2.1;
                let kept = ["mine", "stash@{0}: autostash", "MERGE_AUTOSTASH"]
                    .iter()
                    .any(|place| state.contains(place));
                assert!(kept, "{first}, {between}, {second}: {state}");
                let mut git = run("git", ("", first), &end);
                if !refuses && arks.1.2.contains("'MERGE_AUTOSTASH'") {
                    continue;
                }
                // Only the exit status: the words of `merge` differ in places.
                for said in [&mut arks.1, &mut git.1] {
                    let from = said.1.find("=> ").unwrap_or(0);
                    said.1 = said.1.split_off(from);
                    said.2.clear();
                }
                if arks != git {
                    wrong +=
                        &format!("== {first}; {between}; {second}\narks {arks:?}\ngit  {git:?}\n");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same refusal with fixed values: next to git 2.43 the test above leaves it out.
#[test]
fn new_edits_do_not_take_the_place_of_those_that_wait() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let setup = SETUP.replace("git ", "$P ");
    assert_eq!(sh(dir, ARKS, "", &setup).0, Some(0));
    assert_eq!(
        sh(dir, ARKS, "", "$P merge --autostash --squash clean").0,
        Some(0)
    );
    let look = "$P rev-parse HEAD; $P ls-files -s; $P status --porcelain; cat a e z n
cat .git/MERGE_AUTOSTASH; echo \"stash $($P stash list)\"; ls .git | grep MERGE_";
    sh(dir, ARKS, "", "echo new >> a; echo n > n; $P add n");
    let before = sh(dir, ARKS, "", look);
    assert!(before.1.contains("new\n") && before.1.contains("stash \n"));
    assert!(before.1.contains("MERGE_AUTOSTASH"), "{before:?}");
    for second in [
        "merge --autostash same",
        "merge --autostash --squash same",
        "merge --autostash --no-commit same",
        "pull -q --no-rebase --autostash . same",
    ] {
        let (code, out, err) = sh(dir, ARKS, "", &format!("$P {second}"));
        assert_eq!((code, out.as_str()), (Some(128), ""), "{second}: {err}");
        assert_eq!(
            err,
            "fatal: update_ref failed for ref 'MERGE_AUTOSTASH': cannot lock ref 'MERGE_AUTOSTASH': reference already exists\n"
        );
        assert_eq!(sh(dir, ARKS, "", look), before, "{second}");
    }
}

/// `gc` can remove the commit that `MERGE_AUTOSTASH` names.
#[test]
fn a_missing_autostash_makes_no_entry() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for end in [
        "merge --abort",
        "merge --quit",
        "commit -q -m done",
        "reset -q --hard",
    ] {
        let end = format!("git prune --expire=now; $P {end}");
        let start = ("", "$P merge --autostash --no-commit clean");
        let arks = run(ARKS, start, &end);
        assert!(arks.2.1.contains("stash \n"), "{end}: {arks:?}");
        assert_eq!(arks, run("git", start, &end), "{end}");
    }
}

/// The entry leaves the stash only after `MERGE_AUTOSTASH` names the edits.
#[test]
fn a_file_that_cannot_be_written_leaves_the_entry() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for merge in ["--no-commit clean", "side", "--squash clean"] {
        let start = format!("mkdir .git/MERGE_AUTOSTASH; $P merge --autostash {merge}");
        let (_, seen, state) = run(ARKS, ("", &start), "git show stash@{0}:e");
        assert_eq!(seen.1, "e\nmine\n", "{merge}: {seen:?}");
        assert!(
            state.1.contains("stash@{0}: autostash"),
            "{merge}: {state:?}"
        );
    }
}
