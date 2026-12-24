//! The hooks of a pick that has stopped and is finished with `--continue`.
//!
//! `cherry-pick --continue` and `revert --continue` make the commit as `commit` does.
//! Hooks: <https://git-scm.com/docs/githooks>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const SETUP: &str =
    "set -e; git init -q -b main .; echo 0 > f; echo 0 > k; git add f k; git commit -qm base
git checkout -q -b side; export GIT_AUTHOR_NAME=other; echo s > f; git commit -qam one
echo x > x; git add x; git commit -qm two; git checkout -q main; echo m > f; git commit -qam ours";

const HOOKS: &[&str] = &[
    "none:",
    "pre-commit:exit 1",
    "pre-commit:echo n > n; git add n",
    "pre-commit:echo hooked > k",
    "prepare-commit-msg:shift; echo \"$@\" >> .git/seen",
    "prepare-commit-msg:exit 1",
    "prepare-commit-msg:echo >> \"$1\"; echo more >> \"$1\"",
    "commit-msg:exit 1",
    "commit-msg:echo more >> \"$1\"",
    "commit-msg:: > \"$1\"",
    "commit-msg:grep -v '^#' \"$1\" | grep . > .git/seen",
    "post-commit:git log -1 --format=%s >> .git/seen; exit 1",
];

const CASES: &[&str] = &[
    "$P cherry-pick side~1; echo r > f; git add f => $P cherry-pick --continue",
    "$P cherry-pick -x main..side; echo r > f; git add f => $P cherry-pick --continue",
    "$P cherry-pick -e main..side; echo r > f; git add f => $P cherry-pick --continue",
    "$P cherry-pick main..side; echo r > f; git add f; mkdir h; git config core.hooksPath h => $P cherry-pick --continue",
    "$P revert --no-edit side~1; echo r > f; git add f => $P revert --continue",
    "$P merge side; echo r > f; git add f => $P merge --continue",
    // A hook refuses, the user goes on without it.
    "$P cherry-pick main..side; echo r > f; git add f => $P cherry-pick --continue; rm .git/hooks/*; $P cherry-pick --continue",
    "$P cherry-pick main..side; echo r > f; git add f => $P cherry-pick --continue; $P cherry-pick --abort",
];

const STATE: &str = "git log --format='%an %at %cn%n%B' -4; git log -g --format=%gs -2; git status --porcelain
cat .git/seen; ls .git | grep -E '^(CHERRY|REVERT|MERGE)_|^seq'; cat .git/sequencer/todo | cut -d' ' -f1,3-";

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
    let mut wrong = String::new();
    for hook in hooks {
        for case in cases {
            let (git, arks) = (run("git", hook, case), run(ARKS, hook, case));
            if git != arks {
                wrong += &format!("== {hook}; {case}\ngit {git:?}\narks {arks:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn a_stopped_pick_ends_with_the_hooks_of_commit() {
    compare(HOOKS, CASES);
}

/// Fixed values, for a run without git.
#[test]
fn a_hook_that_refuses_leaves_the_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let script = format!(
        "{}\nset +e; $P cherry-pick side~1; echo r > f; $P add f; mkdir -p .git/hooks
printf '#!/bin/sh\\nexit 1\\n' > .git/hooks/pre-commit; chmod +x .git/hooks/pre-commit
$P cherry-pick --continue; echo $?; $P log -1 --format=%s; ls .git/CHERRY_PICK_HEAD
rm .git/hooks/pre-commit; $P cherry-pick --continue; $P log -1 --format='%an %s'",
        SETUP.replace("git ", "$P ")
    );
    let (_, out, err) = sh(dir, ARKS, &script);
    assert!(
        out.contains("1\nours\n.git/CHERRY_PICK_HEAD\n"),
        "{out}{err}"
    );
    assert!(out.ends_with("other one\n"), "{out}{err}");
}
