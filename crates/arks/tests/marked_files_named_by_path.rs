//! `checkout` and `restore` with paths beside files marked with `--skip-worktree`, compared with
//! stock git, which is only a test oracle. <https://git-scm.com/docs/git-update-index>
//! ("Skip-worktree bit") and <https://git-scm.com/docs/git-restore>
#![cfg(unix)]

use std::process::Command;

/// Two commits; `a`, `d/c` and `d/e` are marked, and the files of `a`, `b` and `d/c` are edited.
const MARKED: &str = "git update-index --skip-worktree a d/c d/e; echo mine > a; echo mine > d/c
echo mine > b; rm d/e";

/// Outside of a sparse checkout a file that is there is a file like any other.
const SPARSE: &str = "git sparse-checkout set --cone in; echo mine > b; mkdir d; echo mine > d/c";

const STATE: &str = r#"echo "= $?"; git ls-files -s -t; git diff --cached --name-status
for f in a b d/c d/e in/x; do if [ -e $f ]; then echo "$f: $(cat $f)"; fi; done"#;

fn run(program: &str, state: &str, command: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let setup = format!(
        "set -e; git init -q -b main .; mkdir d in; for f in a b d/c d/e in/x; do echo one > $f; done\n\
         git add .; git commit -qm one; for f in a b d/c; do echo two > $f; done\n\
         git commit -qam two; {state}; set +e"
    );
    let out = Command::new("sh")
        .args(["-c", &format!("{setup}\n{command}\n{STATE}")])
        .current_dir(tmp.path())
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", tmp.path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// What arks does for each command, which has to be what git does.
fn as_git(state: &str, commands: &[&str]) -> Vec<String> {
    let has_git = Command::new("git").arg("--version").output().is_ok();
    if !has_git {
        eprintln!("stock git not installed; skipped");
        return Vec::new();
    }
    let mut wrong = String::new();
    let mut ends = Vec::new();
    for command in commands {
        let git = run("git", state, command);
        let arks = run(env!("CARGO_BIN_EXE_arks"), state, command);
        assert!(git.contains("in/x"), "{command}: {git}");
        if git != arks {
            wrong += &format!("== {command}\n-- git\n{git}-- arks\n{arks}\n");
        }
        ends.push(arks);
    }
    assert!(wrong.is_empty(), "{wrong}");
    ends
}

#[test]
fn a_file_with_the_mark_is_left_alone() {
    let commands = [
        "$P checkout -- .",
        "$P checkout -f -- .",
        "$P checkout -- a",
        "$P checkout -- a b",
        "$P restore .",
        "$P restore a",
        "$P restore d",
        "$P checkout HEAD -- .",
        "$P checkout HEAD -- a",
        "$P restore -S -W .",
    ];
    for end in as_git(MARKED, &commands) {
        assert!(
            end.contains("a: mine\n") && end.contains("d/c: mine\n"),
            "{end}"
        );
        assert!(!end.contains("d/e: "), "{end}");
    }
}

#[test]
fn another_version_and_the_option_reach_it() {
    let commands = [
        "$P checkout HEAD~1 -- .",
        "$P checkout HEAD~1 -- a",
        "$P restore -s HEAD~1 .",
        "$P restore -s HEAD~1 -S .",
        "$P restore -s HEAD~1 -S -W .",
        "$P checkout --ignore-skip-worktree-bits -- .",
        "$P checkout --ignore-skip-worktree-bits HEAD -- .",
        "$P restore --ignore-skip-worktree-bits a",
    ];
    as_git(MARKED, &commands);
}

#[test]
fn a_file_outside_of_a_sparse_checkout_that_is_there_is_taken() {
    let commands = [
        "$P checkout -- .",
        "$P restore d",
        "$P checkout HEAD -- .",
        "$P checkout -- a",
    ];
    as_git(SPARSE, &commands);
}
