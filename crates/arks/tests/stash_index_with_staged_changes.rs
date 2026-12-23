//! `stash pop --index` and `stash apply --index` when something else is staged.
//!
//! Before the staged changes of the entry come back, git makes the index equal to HEAD.
//! When something was staged, it refuses then: the files and the entry stay, what was
//! staged is gone from the index. Primary: <https://git-scm.com/docs/git-stash>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const SETUP: &str =
    "set -e; git init -q -b main .; echo 1 > f; echo 1 > g; git add f g; git commit -qm base";

/// What the entry holds.
const STASHED: &[&str] = &[
    "echo 2 > f; git add f",
    "echo 2 > f; git add f; echo 3 > f",
    "echo n > n; git add n",
    "git rm -q f",
];

/// What the user has when the entry comes back.
const NOW: &[&str] = &[
    "true",
    "echo 5 > g; git add g",
    "echo 5 > g; git add g; echo 1 > g",
    "echo m > new; git add new",
    "echo m > new; git add new; rm new",
    "git rm -q g",
    "chmod +x g; git add g",
    "echo i > i; git add -N i",
    "echo i > i; git add -N i; echo 5 > g; git add g",
    "echo 5 > g",
    "echo m > n; git add n",
    "echo 9 > g; git commit -qam next; echo 5 > g; git add g",
];

const STATE: &str =
    "git status --porcelain; git ls-files -s; git stash list | wc -l; cat f g new n i";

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

fn run(program: &str, stashed: &str, now: &str, verb: &str) -> (bool, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(
        dir,
        "git",
        &format!("{SETUP}\n{stashed}; git stash -q\n{now}"),
    );
    assert_eq!(code, Some(0), "{err}");
    let (code, ..) = sh(dir, program, &format!("$P stash {verb} -q --index"));
    (code == Some(0), sh(dir, "git", STATE).1)
}

#[test]
fn other_staged_changes_as_git() {
    if !stock_git() {
        return;
    }
    let mut wrong = String::new();
    for stashed in STASHED {
        for now in NOW {
            for verb in ["pop", "apply"] {
                let git = run("git", stashed, now, verb);
                let arks = run(ARKS, stashed, now, verb);
                if git != arks {
                    wrong += &format!("== {stashed}; {now}; {verb}\ngit {git:?}\narks {arks:?}\n");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// What a refusal says: the entry, what the user has, the command.
const REFUSED: &[(&str, &str, &str)] = &[
    // Something else is staged.
    (
        "echo 2 > f; git add f",
        "echo 5 > g; git add g",
        "pop --index",
    ),
    (
        "echo 2 > f; git add f",
        "echo 5 > g; git add g",
        "pop -q --index",
    ),
    (
        "echo 2 > f; git add f",
        "echo 5 > g; git add g",
        "apply --index",
    ),
    ("echo 2 > f; git add f", "echo 5 > g; git add g", "branch b"),
    // The staged change does not fit.
    (
        "echo 2 > f; git add f",
        "echo 5 > f; git add f",
        "pop --index",
    ),
    (
        "echo 2 > f; git add f",
        "echo 5 > f; git add f",
        "pop -q --index",
    ),
    (
        "echo 2 > f; git add f",
        "echo 5 > f; git add f",
        "apply --index",
    ),
    ("echo 2 > f; git add f", "echo 5 > f; git add f", "branch b"),
    // A file of the entry is edited.
    ("echo 2 > f; git add f", "echo 5 > f", "pop --index"),
    ("echo 2 > f; git add f", "echo 5 > f", "pop"),
    ("echo 2 > f; git add f", "echo 5 > f", "pop -q"),
    ("echo 2 > f", "echo 5 > f", "apply --index"),
    ("echo 2 > f", "echo 5 > f", "apply"),
    ("echo 2 > f", "echo 5 > f", "branch b"),
    // The untracked files come back also then, and one that is there stays.
    ("echo 2 > f; echo n > n", "echo 5 > f", "pop"),
    (
        "echo 2 > f; git add f; echo n > n",
        "echo 5 > g; git add g",
        "pop --index",
    ),
    ("echo 2 > f; echo n > n", "echo m > n", "pop"),
    ("echo 2 > f; echo n > n", "echo m > n", "pop -q --index"),
    ("echo 2 > f; echo n > n", "echo 5 > f; echo m > n", "apply"),
    // The index has an unmerged file.
    ("echo 2 > f", UNMERGED, "pop --index"),
    ("echo 2 > f", UNMERGED, "pop -q"),
    ("echo 2 > f", UNMERGED, "apply"),
];

const UNMERGED: &str = "git checkout -q -b side; echo 6 > g; git commit -qam side; \
    git checkout -q main; echo 7 > g; git commit -qam main; ! git merge side > out; rm out";

#[test]
fn a_refusal_ends_with_128_and_says_what_git_says() {
    if !stock_git() {
        return;
    }
    let newest = !sh(Path::new("."), "git", "git --version")
        .1
        .contains(" 2.43.");
    let mut wrong = String::new();
    for (stashed, now, command) in REFUSED {
        let [git, arks] = ["git", ARKS].map(|program| {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let setup = format!("{SETUP}\n{stashed}; git stash -q -u\n{now}");
            let (code, _, err) = sh(dir, "git", &setup);
            assert_eq!(code, Some(0), "{setup}: {err}");
            let said = sh(dir, program, &format!("$P stash {command}"));
            (said, sh(dir, "git", STATE).1)
        });
        let ((git_code, git_out, mut git_err), git_state) = git;
        let ((code, out, err), state) = arks;
        if !newest && *now == UNMERGED {
            // Only the newer git gives a reason on standard error.
            git_err = "error: could not write index\n".into();
        }
        let status = code == Some(128) && matches!(git_code, Some(1 | 128));
        if !status || (&out, &err, &state) != (&git_out, &git_err, &git_state) {
            wrong += &format!(
                "== {stashed}; {now}; {command}\n\
                 git {git_code:?} {git_out:?} {git_err:?} {git_state:?}\n\
                 arks {code:?} {out:?} {err:?} {state:?}\n"
            );
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A conflict in the files is no refusal.
#[test]
fn a_conflict_ends_with_1() {
    if !stock_git() {
        return;
    }
    for command in ["pop", "pop --index", "apply"] {
        for program in ["git", ARKS] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let setup = format!("{SETUP}\necho 2 > f; git stash -q\necho 5 > f; git commit -qam c");
            assert_eq!(sh(dir, "git", &setup).0, Some(0));
            let (code, out, _) = sh(dir, program, &format!("$P stash {command}"));
            assert_eq!(code, Some(1), "{program} {command}: {out}");
            assert_eq!(
                out.ends_with("The stash entry is kept in case you need it again.\n"),
                command.starts_with("pop"),
                "{program} {command}: {out}"
            );
        }
    }
}
