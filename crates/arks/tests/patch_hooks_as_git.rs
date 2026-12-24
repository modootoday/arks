//! The hooks of `am`, and of `rebase --apply`, which applies its commits as patches.
//!
//! Hooks: <https://git-scm.com/docs/githooks#_applypatch_msg>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const SETUP: &str = "set -e; git init -q -b main .; echo 0 > f; git add f; git commit -qm base
git checkout -q -b side; echo a > a; git add a; git commit -qm one; echo b > b; git add b; git commit -qm two
git format-patch -q -o .git/p main; git checkout -q main; echo o > o; git add o; git commit -qm ours
git checkout -q -b taken main; echo x > a; git add a; git commit -qm taken; git checkout -q main";

const HOOKS: &[&str] = &[
    "applypatch-msg:echo \"$1 $(git log -1 --format=%s) $(git diff --cached --name-only)\" >> .git/seen; cat \"$1\" >> .git/seen",
    "applypatch-msg:echo more >> \"$1\"",
    "applypatch-msg:exit 1",
    "pre-applypatch:echo \"$# $(git log -1 --format=%s) $(git diff --cached --name-only)\" >> .git/seen",
    "pre-applypatch:exit 1",
    "pre-applypatch:echo n > n; git add n",
    "post-applypatch:echo \"$# $(git log -1 --format=%s)\" >> .git/seen; exit 1",
    "pre-commit:echo ran > .git/seen; exit 1",
    "commit-msg:echo ran > .git/seen; exit 1",
    "prepare-commit-msg:echo ran > .git/seen; exit 1",
    "post-commit:echo ran > .git/seen",
    "pre-rebase:echo \"$@\" > .git/seen; exit 1",
    "post-checkout:echo \"$# $3\" >> .git/seen",
    "post-rewrite:echo \"$@\" >> .git/seen; cat >> .git/seen",
];

const CASES: &[&str] = &[
    "$P am -q .git/p/*",
    "$P am -q --signoff .git/p/*",
    "$P am -q -3 .git/p/*",
    "$P am -q --no-verify .git/p/*",
    "git checkout -q side => $P rebase -q --apply main",
    "git checkout -q side => $P rebase -q --apply --signoff main",
    "git checkout -q side => $P rebase -q --apply --no-verify main",
    "git checkout -q taken; $P am -q -3 .git/p/*; echo z > a; git add a => $P am --continue",
    "git checkout -q side; $P rebase -q --apply taken; echo z > a; git add a => $P rebase --continue",
    // A hook refuses, the user goes on without it.
    "git checkout -q main => $P am -q .git/p/*; rm .git/hooks/*; $P am --skip",
    "git checkout -q side => $P rebase -q --apply main; rm .git/hooks/*; $P rebase --skip",
    "git checkout -q main => $P am -q .git/p/*; rm .git/hooks/*; $P am --continue",
    "git checkout -q side => $P rebase -q --apply main; rm .git/hooks/*; $P rebase --continue",
];

const STATE: &str = "git log --format='%an %s%n%b' -4; git status --porcelain; cat .git/seen; ls .git | grep ^rebase";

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

/// The exit status of `case` with `hook` (`<name>:<script>`), and what is there afterwards.
fn run(program: &str, hook: &str, case: &str) -> (Option<i32>, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, _, err) = sh(dir, "git", SETUP);
    assert_eq!(code, Some(0), "{err}");
    let (start, end) = case.split_once(" => ").unwrap_or(("true", case));
    sh(dir, program, start);
    let (name, script) = hook.split_once(':').unwrap();
    let hooks = dir.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let file = hooks.join(name);
    std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (code, ..) = sh(dir, program, end);
    (code, sh(dir, "git", STATE).1)
}

/// Every hook in turn with every case: what git and arks say and leave must be equal.
fn compare(hooks: &[&str], cases: &[&str]) {
    if !stock_git() {
        return;
    }
    let version = Command::new("git").arg("--version").output().unwrap();
    let older = String::from_utf8_lossy(&version.stdout).contains(" 2.43.");
    let mut wrong = String::new();
    for hook in hooks {
        for case in cases {
            let (mut git, arks) = (run("git", hook, case), run(ARKS, hook, case));
            if hook.starts_with("pre-rebase") && older && (git.0, arks.0) == (Some(128), Some(1)) {
                // Refused with 128 in git 2.43.0, with 1 in 2.56.1 and in arks.
                git.0 = arks.0;
            }
            if git != arks {
                wrong += &format!("== {hook}; {case}\ngit {git:?}\narks {arks:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn the_hooks_around_a_patch_as_git() {
    compare(HOOKS, CASES);
}

/// `pre-applypatch` ends while another program holds the lock of the index.
const LOCKED: &[&str] = &[
    "echo other > \"${GIT_INDEX_FILE:-.git/index}.lock\"",
    "echo n > n; git add n; echo other > \"${GIT_INDEX_FILE:-.git/index}.lock\"",
];

const LOCKED_CASES: &[(&str, &str)] = &[
    ("$P am -q .git/p/*", "am"),
    ("$P am -q -3 .git/p/*", "am"),
    (
        "cp .git/index .git/own.idx; export GIT_INDEX_FILE=.git/own.idx; $P am -q .git/p/*",
        "am",
    ),
    (
        "git checkout -q side => $P rebase -q --apply main",
        "rebase",
    ),
    (
        "git checkout -q taken; $P am -q -3 .git/p/*; echo z > a; git add a => $P am --continue",
        "am",
    ),
    (
        "git checkout -q side; $P rebase -q --apply taken; echo z > a; git add a => $P rebase --continue",
        "rebase",
    ),
];

/// The lock stays, there is no commit, and `--continue` works when the lock is gone.
#[test]
fn a_held_lock_stops_before_the_commit() {
    if !stock_git() {
        return;
    }
    for script in LOCKED {
        for (case, command) in LOCKED_CASES {
            let said = ["git", ARKS].iter().map(|program| {
                let hook = format!("pre-applypatch:{script}");
                let case = format!(
                    "{case}; echo \"=> $?\" > .git/seen; cat .git/*.lock >> .git/seen
                     git log --format=%s -1 >> .git/seen; git ls-files -s >> .git/seen
                     rm -r .git/*.lock .git/hooks; $P {command} --continue"
                );
                run(program, &hook, &case)
            });
            let said: Vec<_> = said.collect();
            let ctx = format!("{script}; {case}: {said:?}");
            assert!(said.iter().all(|s| *s == said[0]), "{ctx}");
            let refused = if *command == "am" {
                "=> 128\nother\n"
            } else {
                "=> 1\nother\n"
            };
            assert!(said[0].1.contains(refused), "{ctx}");
        }
    }
}

/// Fixed values, for a run without git.
#[test]
fn the_apply_backend_runs_the_patch_hooks() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let script = format!(
        "{}\n$P checkout -q side; mkdir -p .git/hooks
for h in applypatch-msg pre-applypatch post-applypatch post-commit; do
printf '#!/bin/sh\\necho %s >> .git/seen\\n' $h > .git/hooks/$h; chmod +x .git/hooks/$h; done
$P rebase -q --apply main; cat .git/seen",
        SETUP
            .replace("git format-patch -q -o .git/p main; ", "")
            .replace("git ", "$P ")
    );
    let (_, out, err) = sh(dir, ARKS, &script);
    let one = "applypatch-msg\npre-applypatch\npost-applypatch\n";
    assert_eq!(out, one.repeat(2), "{err}");
}
