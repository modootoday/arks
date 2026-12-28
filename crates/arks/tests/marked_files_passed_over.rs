//! Files marked with `--assume-unchanged` or `--skip-worktree` are neither reported nor recorded,
//! compared with stock git, which is only a test oracle.
//! <https://git-scm.com/docs/git-update-index> ("Using assume-unchanged bit", "Skip-worktree bit")
#![cfg(unix)]

use std::process::Command;

const STATE: &str = r#"echo "= $?"; git ls-files -v; git show :d/t; git show HEAD:d/t; cat d/t
git log --format=%s --name-status"#;

fn run(program: &str, mark: &str, change: &str, command: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let setup = format!(
        "set -e; git init -q -b main .; mkdir d; echo one > d/t; echo one > k; git add d/t k\n\
         git commit -qm base; git update-index {mark} d/t; {change}; echo two > k; set +e"
    );
    let out = Command::new("sh")
        .args(["-c", &format!("{setup}\n{command}\n{STATE}")])
        .current_dir(tmp.path())
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_EDITOR", "true")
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

fn compare(marks: &[&str], commands: &[&str]) {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for mark in marks {
        for change in ["echo edited > d/t", "rm d/t"] {
            for command in commands {
                let git = run("git", mark, change, command);
                let arks = run(env!("CARGO_BIN_EXE_arks"), mark, change, command);
                assert!(git.contains("base"), "{command}: {git}");
                if git != arks {
                    let case = format!("{mark}, {change}: {command}");
                    wrong += &format!("== {case}\n-- git\n{git}-- arks\n{arks}\n");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn a_marked_file_is_passed_over() {
    let commands = [
        "$P status --porcelain",
        "$P diff --name-status",
        "$P diff --name-status HEAD",
        "$P diff-files --name-status",
        "$P diff-index --name-status HEAD",
        "$P ls-files -m",
        "$P add -A",
        "$P add -u",
        "$P add .",
        "$P add --dry-run -A",
        "$P commit -qam x",
    ];
    compare(&["--assume-unchanged", "--skip-worktree"], &commands);
}

/// A path that is named to `commit` counts, unless `--include` is given.
#[test]
fn a_named_file_is_committed() {
    let commands = [
        "$P add d/t",
        "$P commit -qm x d/t",
        "$P commit -qm x .",
        "$P commit -qm x k",
        "$P commit -qm x -i d/t >/dev/null",
    ];
    compare(&["--assume-unchanged"], &commands);
}

#[test]
fn commit_with_paths_leaves_a_file_with_skip_worktree_out() {
    let stage = "git update-index --cacheinfo 100644,$(git hash-object -w k),d/t
                 git update-index --skip-worktree d/t";
    let paths = [
        ".",
        "d",
        "d/t",
        "d/t k",
        "-o d",
        "-i .",
        "-i d/t",
        "'*'",
        "--dry-run --short .",
    ];
    let mut commands = Vec::new();
    for paths in paths {
        commands.push(format!("$P commit -qm x {paths}"));
        commands.push(format!("{stage}; $P commit -qm x {paths}"));
    }
    let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
    compare(&["--skip-worktree"], &commands);
}
