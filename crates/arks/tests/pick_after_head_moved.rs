//! `cherry-pick` and `revert` of several commits when `HEAD` moved after a stop.
//!
//! `--abort` goes back only from where the sequence left `HEAD`: another branch,
//! or commits made by hand, stay. `--continue` takes up the list after the commit
//! that stopped. Git behaviour:
//! <https://git-scm.com/docs/git-cherry-pick#_sequencer_subcommands>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The commits `first~2..first`, `middle~2..middle` and `last~2..last` conflict in
/// `a` at their first, second and third commit, `twice` at all, `mixed` at its first
/// and third one; `main` has a list to revert.
const SETUP: &str = "set -e; git init -q -b main .
s() { echo $1 > $1; git add $1; git commit -qm $1; }
c() { echo 2 > a; git commit -qam conf-$1; }
echo 1 > a; echo e > e; git add a e; git commit -qm base
git checkout -q -b first; c f; s f2; s f3
git checkout -q -b middle main; s m1; c m; s m3
git checkout -q -b last main; s l1; s l2; c l
git checkout -q -b twice main; for i in 2 7 8; do echo $i > a; git commit -qam t$i; done
git checkout -q -b mixed main; c x; s x2; echo 7 > a; git commit -qam x3
git checkout -q -b other main; s own; s work
git checkout -q main; s r1; echo 5 > a; git commit -qam five; s r3; echo 3 > a; git commit -qam three
git branch same; git tag start";

/// The list, and at which of its commits it stops.
const PICKS: &[(&str, &str)] = &[
    ("cherry-pick", "first~3..first"),
    ("cherry-pick", "middle~3..middle"),
    ("cherry-pick", "last~3..last"),
    ("cherry-pick", "middle~1"),
    ("revert", "--no-edit main~1 main~2 main~3"),
    ("revert", "--no-edit main~2 main~1 main~3"),
    ("revert", "--no-edit main~1 main~3 main~2"),
    ("revert", "--no-edit main~2"),
    ("cherry-pick", "twice~3..twice"),
    ("revert", "--no-edit twice twice~1 twice~2"),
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
];

const STATE: &str = "git symbolic-ref -q HEAD || echo detached; git log --format=%s -12
for b in main same other; do echo $b; git log --format=%s -12 $b; done
git ls-files -s; git status --porcelain --untracked-files=no; cat a e
ls .git | grep -E '^(CHERRY_PICK|REVERT)_HEAD|^MERGE_|^sequencer'; cat .git/sequencer/todo
git rev-parse HEAD | cmp -s - .git/sequencer/abort-safety || echo not at HEAD";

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

/// A stop, a move and an edit in `e`, then `command`: its status, whether it
/// warned, and what is there.
fn run(
    program: &str,
    (op, list): (&str, &str),
    moved: &str,
    end: &str,
) -> (Option<i32>, bool, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(dir, program, SETUP);
    assert_eq!(code, Some(0), "{err}");
    let (code, _, err) = sh(dir, program, &format!("$P {op} {list}"));
    assert_eq!(code, Some(1), "{op} {list} stops: {err}");
    let (code, _, err) = sh(dir, program, &format!("{moved}\necho mine >> e"));
    assert_eq!(code, Some(0), "{moved}: {err}");
    let (code, _, err) = sh(dir, program, &format!("O={op}; $P {op} {end}"));
    let warned = err.contains("You seem to have moved HEAD");
    (code, warned, sh(dir, program, STATE).1)
}

fn compare(end: &str) {
    if !stock_git() {
        return;
    }
    let wrong: Vec<String> = std::thread::scope(|scope| {
        let jobs: Vec<_> = PICKS
            .iter()
            .map(|pick| {
                scope.spawn(move || {
                    let mut wrong = Vec::new();
                    for moved in MOVES {
                        let (git, arks) =
                            (run("git", *pick, moved, end), run(ARKS, *pick, moved, end));
                        if git != arks {
                            wrong.push(format!(
                                "{pick:?}; {moved}; {end}\ngit {git:#?}\narks {arks:#?}"
                            ));
                        }
                    }
                    wrong
                })
            })
            .collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap()).collect()
    });
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn abort_as_git() {
    compare("--abort");
}

#[test]
fn quit_as_git() {
    compare("--quit");
}

/// Without git: the tips of both branches and the edit after `--abort`.
#[test]
fn abort_keeps_the_branch_the_user_went_to() {
    for (moved, tip) in [
        ("$P checkout -q -f other", "work"),
        ("echo 4 > a; git add a; $P commit -qm mine", "mine"),
        ("$P reset -q --hard HEAD~1", "r3"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let script = format!(
            "{}\n$P cherry-pick first~3..first && exit 9
{moved}; echo mine >> e; $P cherry-pick --abort || exit 8
$P log --format=%s -1; $P log --format=%s -1 other; $P log --format=%s -1 same; tail -n 1 e; ls .git/sequencer",
            SETUP.replace("git ", "$P ")
        );
        let (_, out, err) = sh(dir, ARKS, &script);
        let said: Vec<&str> = out.lines().rev().take(4).collect();
        assert_eq!(said, ["mine", "three", "work", tip], "{moved}: {out}{err}");
        assert!(err.contains("Not rewinding, check your HEAD!"), "{err}");
    }
}

/// Lists that stop twice, with and without a commit between that applies.
const TWICE: &[(&str, &str)] = &[
    ("cherry-pick", "twice~3..twice"),
    ("cherry-pick", "mixed~3..mixed"),
    ("revert", "--no-edit twice twice~1 twice~2"),
    ("revert", "--no-edit mixed main~1 mixed~2"),
];

/// From the first stop to the second one.
const WAYS: &[&str] = &[
    "echo 4 > a; git add a; $P OP --continue",
    "$P OP --skip",
    "echo 4 > a; git add a; $P commit -qm mine; $P OP --continue",
    "$P checkout -q -f other; $P OP --continue",
];

/// A second stop, then `end`: its status, whether it warned, and what is there. The
/// sequence has left `HEAD` where it stopped.
fn after_a_second_stop(
    program: &str,
    (op, list): (&str, &str),
    way: &str,
    end: &str,
) -> (String, Option<i32>, bool, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    sh(dir, "git", SETUP);
    let (code, _, err) = sh(dir, program, &format!("$P {op} {list}"));
    assert_eq!(code, Some(1), "{op} {list} stops: {err}");
    let (code, _, err) = sh(dir, program, &way.replace("OP", op));
    assert_eq!(code, Some(1), "{op} {list}; {way} stops: {err}");
    let stop = sh(dir, "git", STATE).1;
    assert!(!stop.contains("not at HEAD"), "{op} {list}; {way}: {stop}");
    let (code, _, err) = sh(dir, program, &format!("echo mine >> e; $P {op} {end}"));
    let warned = err.contains("You seem to have moved HEAD");
    (stop, code, warned, sh(dir, "git", STATE).1)
}

#[test]
fn abort_after_a_second_stop_goes_back_as_git() {
    if !stock_git() {
        return;
    }
    for list in TWICE {
        for way in WAYS {
            let git = after_a_second_stop("git", *list, way, "--abort");
            let arks = after_a_second_stop(ARKS, *list, way, "--abort");
            assert_eq!(
                (git.1, git.2, git.3),
                (arks.1, arks.2, arks.3),
                "{list:?}; {way}"
            );
        }
    }
}

#[test]
fn quit_after_a_second_stop_as_git() {
    if !stock_git() {
        return;
    }
    for list in TWICE {
        for way in WAYS {
            let said = |program| after_a_second_stop(program, *list, way, "--quit");
            assert_eq!(said("git"), said(ARKS), "{list:?}; {way}");
        }
    }
}

/// Without git: `--abort` after a second stop goes back to the start and says nothing.
#[test]
fn abort_after_a_second_stop_goes_back() {
    for way in &WAYS[..3] {
        for list in ["twice~3..twice", "mixed~3..mixed"] {
            let tmp = tempfile::tempdir().unwrap();
            let script = format!(
                "{}\n$P cherry-pick {list} && exit 9
{} && exit 8; echo mine >> e; $P cherry-pick --abort || exit 7
$P log --format=%s -1; cat a; tail -n 1 e; ls .git/sequencer",
                SETUP.replace("git ", "$P "),
                way.replace("OP", "cherry-pick").replace("git ", "$P ")
            );
            let (_, out, err) = sh(tmp.path(), ARKS, &script);
            assert!(
                out.ends_with("three\n3\nmine\n"),
                "{list}; {way}: {out}{err}"
            );
            assert!(!err.contains("moved HEAD"), "{list}; {way}: {err}");
        }
    }
}

/// `switch` stays on the branch while a pick waits.
#[test]
fn switch_refuses() {
    if !stock_git() {
        return;
    }
    for pick in [
        "cherry-pick first~3..first",
        "cherry-pick middle~1",
        "revert --no-edit main~2",
    ] {
        for to in [
            "other",
            "-c new",
            "-f other",
            "--detach HEAD",
            "--orphan new",
        ] {
            let said = |program: &str| {
                let tmp = tempfile::tempdir().unwrap();
                sh(tmp.path(), program, SETUP);
                sh(
                    tmp.path(),
                    program,
                    &format!("$P {pick}; echo 4 > a; git add a"),
                );
                let (code, _, err) = sh(tmp.path(), program, &format!("$P switch {to}"));
                (code, err, sh(tmp.path(), program, STATE).1)
            };
            assert_eq!(said("git"), said(ARKS), "{pick}; switch {to}");
        }
    }
}

#[test]
fn continue_as_git() {
    compare("--continue");
}

/// A resolution that is what `HEAD` has already makes no commit.
#[test]
fn continue_after_an_empty_resolution_as_git() {
    if !stock_git() {
        return;
    }
    for pick in [
        "cherry-pick first~3..first",
        "cherry-pick --allow-empty first~3..first",
        "cherry-pick --keep-redundant-commits middle~1",
        "revert --no-edit main~2 main~1",
        "revert --no-edit main~2",
    ] {
        let op = pick.split(' ').next().unwrap();
        for next in [
            ":",
            "$P OP --skip",
            "$P commit -q --allow-empty -m mine; $P OP --continue",
        ] {
            let said = |program: &str| {
                let tmp = tempfile::tempdir().unwrap();
                sh(tmp.path(), program, SETUP);
                let script = format!("$P {pick}; git checkout -q HEAD -- a");
                sh(tmp.path(), program, &script);
                let (code, out, err) = sh(tmp.path(), program, &format!("$P {op} --continue"));
                assert_eq!(code, Some(1), "{pick}: {out}{err}");
                let (next, ..) = sh(tmp.path(), program, &next.replace("OP", op));
                (out, err, next, sh(tmp.path(), program, STATE).1)
            };
            assert_eq!(said("git"), said(ARKS), "{pick}; {next}");
        }
    }
}

/// `--continue` begins again from where `HEAD` is now.
#[test]
fn abort_after_the_next_stop_as_git() {
    compare("--continue; $P $O --abort");
}

/// A commit that was refused over a file or an edit of the user, in a list:
/// `end` goes on after it, whether the file is still there or not.
fn after_a_refusal(end: &str) {
    if !stock_git() {
        return;
    }
    // The branch, its commits from first to last, and what stands in their way.
    let lists = [
        ("cherry-pick", "main", "adds~2 adds~1 adds", "n"),
        ("cherry-pick", "main", "edits~2 edits~1 edits", "t"),
        ("revert --no-edit", "dels", "dels~2 dels~1 dels", "f"),
        ("revert --no-edit", "edits", "edits~2 edits~1 edits", "t"),
    ];
    let setup = "set -e; git init -q -b main .
for i in 1 2 3; do echo t > t$i; echo f > f$i; done; echo e > a; echo e > e
git add .; git commit -qm base
git checkout -q -b adds; for i in 1 2 3; do echo n > n$i; git add n$i; git commit -qm add$i; done
git checkout -q -b edits main; for i in 1 2 3; do echo E > t$i; git commit -qam edit$i; done
git checkout -q -b dels main; for i in 1 2 3; do git rm -q f$i; git commit -qm del$i; done
git branch same main; git branch other main";
    let state = "git log --format=%s -12; git status --porcelain; head -n9 n? f? t? 2>&1
ls .git | grep -E '^(CHERRY_PICK|REVERT)_HEAD|^MERGE_|^sequencer'; cat .git/sequencer/todo
git rev-parse HEAD | cmp -s - .git/sequencer/abort-safety || echo not at HEAD";
    for (command, branch, list, name) in lists {
        for at in 1..=3 {
            let file = format!("{name}{at}");
            for clear in [":".to_string(), format!("rm {file}; git checkout -q -- .")] {
                let said = |program: &str| {
                    let tmp = tempfile::tempdir().unwrap();
                    let dir = tmp.path();
                    let (code, _, err) = sh(dir, program, setup);
                    assert_eq!(code, Some(0), "{err}");
                    sh(
                        dir,
                        program,
                        &format!("git checkout -q {branch}; echo mine > {file}"),
                    );
                    let (code, _, err) = sh(dir, program, &format!("$P {command} {list}"));
                    assert_eq!(code, Some(128), "{err}");
                    let op = command.split(' ').next().unwrap();
                    let (code, ..) = sh(dir, program, &format!("{clear}; $P {op} {end}"));
                    (code, sh(dir, program, state).1)
                };
                let (git, arks) = (said("git"), said(ARKS));
                assert_eq!(git, arks, "{command} {list}, {file}; {clear}; {end}");
            }
        }
    }
}

/// As in git the refused commit is left out; it is not tried a second time.
#[test]
fn continue_goes_on_after_a_refused_commit() {
    after_a_refusal("--continue");
}

#[test]
fn skip_as_git() {
    compare("--skip");
}

#[test]
fn skip_goes_on_after_a_refused_commit() {
    after_a_refusal("--skip");
}

/// Other commands while a list waits: exit status and what is there.
const NEXT: &[&str] = &[
    "$P cherry-pick middle~2",
    "$P cherry-pick middle~2; $P cherry-pick --continue",
    "$P cherry-pick middle~2; $P cherry-pick --abort",
    "$P cherry-pick twice",
    "$P cherry-pick twice; $P cherry-pick --abort",
    "$P cherry-pick twice; $P cherry-pick --skip; $P cherry-pick --abort",
    "$P cherry-pick middle~1; echo 4 > a; git add a; $P cherry-pick --continue",
    "$P cherry-pick last~3..last~1",
    "$P revert --continue",
    "$P revert --skip",
    "$P revert --abort",
    "$P revert --no-edit main~2; $P revert --abort",
    "$P cherry-pick --skip; git rev-parse ORIG_HEAD",
    "$P cherry-pick --abort; git rev-parse ORIG_HEAD",
];

#[test]
fn next_command_as_git() {
    if !stock_git() {
        return;
    }
    for moved in [":", "$P reset -q --hard", "$P checkout -q -f other"] {
        for next in NEXT {
            let said = |program: &str| {
                let tmp = tempfile::tempdir().unwrap();
                sh(tmp.path(), program, SETUP);
                sh(tmp.path(), program, "$P cherry-pick first~3..first");
                sh(tmp.path(), program, moved);
                let (code, ..) = sh(tmp.path(), program, next);
                (code, sh(tmp.path(), program, STATE).1)
            };
            assert_eq!(said("git"), said(ARKS), "{moved}; {next}");
        }
    }
}

/// A revert that changes nothing leaves no commit that is stopped.
#[test]
fn empty_revert_as_git() {
    if !stock_git() {
        return;
    }
    for list in ["other", "other main~1", "main~1 other main~3"] {
        for next in [
            ":",
            "$P revert --continue",
            "$P revert --skip",
            "$P revert --abort",
        ] {
            let said = |program: &str| {
                let tmp = tempfile::tempdir().unwrap();
                sh(tmp.path(), program, SETUP);
                let (stop, ..) = sh(tmp.path(), program, &format!("$P revert --no-edit {list}"));
                let (code, ..) = sh(tmp.path(), program, next);
                (stop, code, sh(tmp.path(), program, STATE).1)
            };
            assert_eq!(said("git"), said(ARKS), "revert {list}; {next}");
        }
    }
}

#[test]
fn status_names_the_list() {
    if !stock_git() {
        return;
    }
    for pick in [
        "cherry-pick first~3..first",
        "revert --no-edit main~2 main~1",
    ] {
        for moved in [
            ":",
            "$P reset -q --hard",
            "$P checkout -q -f other",
            "$P checkout -q -f other; echo n > a",
        ] {
            let said = |program: &str| {
                let tmp = tempfile::tempdir().unwrap();
                sh(tmp.path(), program, SETUP);
                sh(tmp.path(), program, &format!("$P {pick}"));
                sh(tmp.path(), program, moved);
                sh(tmp.path(), program, "$P status").1
            };
            assert_eq!(said("git"), said(ARKS), "{pick}; {moved}");
        }
    }
}

/// A second list is refused, with staged work or without. The one that waits keeps
/// every byte, and `--abort` means that one.
#[test]
fn a_refused_second_list_leaves_the_first() {
    if !stock_git() {
        return;
    }
    let ends = |program: &str, work: &str, second: &str| {
        let tmp = tempfile::tempdir().unwrap();
        sh(tmp.path(), program, SETUP);
        sh(tmp.path(), program, "$P cherry-pick middle~3..middle");
        sh(tmp.path(), program, work);
        let see = || sh(tmp.path(), "git", "cd .git/sequencer; ls; cat *").1;
        let before = see();
        let refused = sh(tmp.path(), program, second);
        assert!(!before.is_empty() && before == see(), "{program} {second}");
        let abort = sh(tmp.path(), program, "$P cherry-pick --abort");
        (refused.0, abort.0, sh(tmp.path(), "git", STATE).1)
    };
    for work in ["echo r > a; git add a", "echo r > e; git add e", ":"] {
        for second in [
            "$P cherry-pick first~3..first",
            "$P cherry-pick -n first~3..first",
            "$P revert --no-edit main~2..main",
        ] {
            let git = ends("git", work, second);
            assert_eq!(git, ends(ARKS, work, second), "{work}; {second}");
            assert_eq!(git.0, Some(128), "{work}; {second}");
        }
    }
}

/// The first pick is made and the second refused: the list stays, as in git. So does a
/// list of `-n` that stops over staged work.
#[test]
fn a_later_refusal_leaves_the_list_as_git() {
    if !stock_git() {
        return;
    }
    let ends = |program: &str, before: &str, list: &str, then: &str, end: &str| {
        let tmp = tempfile::tempdir().unwrap();
        sh(tmp.path(), program, SETUP);
        sh(tmp.path(), program, before);
        let refused = sh(tmp.path(), program, &format!("$P cherry-pick {list}"));
        sh(tmp.path(), program, then);
        let state = sh(tmp.path(), "git", STATE).1;
        let ended = sh(tmp.path(), program, &format!("$P cherry-pick {end}"));
        let after = sh(tmp.path(), "git", &format!("{STATE}; cat m1 m3 n")).1;
        if list.starts_with("-n") && end == "--quit" {
            // What the first commit adds is staged and on disk.
            assert!(after.contains("\nA  m1\n"), "{program}: {after}");
        }
        (refused.0, state, ended.0, after)
    };
    let staged = "echo r > e; git add e; echo n > n; git add n";
    for end in ["--abort", "--quit"] {
        for (before, list, then) in [
            ("echo mine > m3", "last~2 last~1 middle", staged),
            ("echo mine > m3", "last~2 last~1 middle", "echo r > e"),
            (staged, "-n middle~3..middle", ":"),
            ("echo r > e", "-n middle~3..middle", ":"),
        ] {
            let git = ends("git", before, list, then, end);
            assert!(git.1.contains("sequencer"), "{list}: {}", git.1);
            let arks = ends(ARKS, before, list, then, end);
            assert_eq!(git, arks, "{before}; {list}; {then}; {end}");
        }
    }
}
