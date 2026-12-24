//! `add`, `commit` and `diff` in a sparse checkout, compared with stock git, which is only a
//! test oracle. <https://git-scm.com/docs/git-sparse-checkout>
#![cfg(unix)]

use std::process::Command;

/// Sparse on `d1`, with an edit and a new file there.
const SETUP: &str = r#"set -e; git init -q -b main .; mkdir d1 d3; echo 1 > d1/f; echo 1 > d3/f; git add .
git commit -qm base; git sparse-checkout set d1; echo 2 > d1/f; echo n > d1/n; set +e"#;

const STATE: &str = r#"echo "= $?"; git ls-files -t -s; git status --porcelain; git log --format=%s --name-status
git stash list"#;

fn run(program: &str, command: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new("sh")
        .args(["-c", &format!("{SETUP}\n{command}\n{STATE}")])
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

#[test]
fn a_file_outside_is_no_deletion() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for command in [
        "$P commit -qam x",
        "$P commit -qm x .",
        "$P commit -q --amend -am x",
        "$P add -A",
        "$P add .",
        "$P add -u",
        "$P add --renormalize .",
        "$P add d3 2>&1 | grep -v ^hint",
        "$P add d3/f 2>/dev/null",
        "$P add d1 d3 2>/dev/null",
        "$P add --sparse d1",
        "$P status --porcelain",
        "$P diff --name-status",
        "$P diff --name-status HEAD",
        "$P diff-files --name-status",
        "$P diff-index --name-status HEAD",
        "git commit -qam x; $P diff --quiet",
        "rm d1/f; $P commit -qam x",
    ] {
        let (git, arks) = (
            run("git", command),
            run(env!("CARGO_BIN_EXE_arks"), command),
        );
        assert!(git.contains("S 100644"), "{command}: {git}");
        if git != arks {
            wrong += &format!("== {command}\n-- git\n{git}-- arks\n{arks}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
