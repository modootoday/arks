//! `prepare-commit-msg` and `commit-msg` of `commit`: what they are given, and what
//! becomes of the message that they leave.
//!
//! Hooks: <https://git-scm.com/docs/githooks#_prepare_commit_msg>.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const SETUP: &str = "set -e; git init -q -b main .; echo 0 > f; echo 0 > g; git add f g; git commit -qm base
git checkout -q -b side; echo s > f; git commit -qam side; git checkout -q -b clean main; echo c > c
git add c; git commit -qm clean; git checkout -q main; echo m > f; git commit -qam ours; echo 2 > g; echo t > .git/T";

const HOOKS: &[&str] = &[
    "prepare-commit-msg:shift; echo \"$@\" > .git/seen",
    "prepare-commit-msg:echo \"# comment\" >> \"$1\"; echo more >> \"$1\"",
    "prepare-commit-msg:exit 1",
    "commit-msg:cat \"$1\" > .git/seen",
    "commit-msg:printf '# comment\\n\\n\\nmore  \\n\\n' >> \"$1\"",
    "commit-msg:: > \"$1\"",
    "commit-msg:echo '# comment' > \"$1\"",
    "commit-msg:exit 1",
    "post-commit:git log -1 --format=%s > .git/seen; exit 1",
    "post-rewrite:echo \"$@\" > .git/seen; cat >> .git/seen",
];

const CASES: &[&str] = &[
    "$P commit -qam one",
    "$P commit -qam one --cleanup=verbatim",
    "$P commit -qa -F .git/T",
    "$P commit -qa -C side",
    "$P commit -qa --amend --no-edit",
    "$P commit -qa --fixup main",
    "GIT_EDITOR='echo typed >' $P commit -qa",
    "GIT_EDITOR='echo typed >' $P commit -qa -t .git/T",
    "$P commit -qam one --no-verify",
    "$P merge -q --squash clean => GIT_EDITOR='echo typed >' $P commit -qa",
    "$P merge -q --squash side; echo r > f => GIT_EDITOR='echo typed >' $P commit -qa",
    "$P merge -q side; echo r > f => GIT_EDITOR='echo typed >' $P commit -qa",
    "$P cherry-pick side; echo r > f => GIT_EDITOR='echo typed >' $P commit -qa",
    "$P revert --no-commit side~0; echo r > f => GIT_EDITOR='echo typed >' $P commit -qa",
];

/// `COMMIT_EDITMSG` without the template of the editor is not compared.
const STATE: &str = "git log -1 --format=%B; git status --porcelain; grep -v '^#' .git/seen
ls .git | grep -E '^(CHERRY|REVERT|MERGE|SQUASH)_'";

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
fn the_message_hooks_of_commit_as_git() {
    compare(HOOKS, CASES);
}

/// Fixed values, for a run without git.
#[test]
fn the_clean_up_comes_after_the_hook() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let script = r##"$P init -q -b main .; mkdir -p .git/hooks; cd .git/hooks
printf '#!/bin/sh\necho "# gone" >> "$1"\n' > commit-msg; chmod +x commit-msg; cd ../..
echo 1 > f; $P add f; GIT_EDITOR='echo typed >' $P commit -q; $P log --format=%B"##;
    let (_, out, err) = sh(dir, ARKS, script);
    assert_eq!(out, "typed\n\n", "{err}");
}
