//! A file with more than 200,000 lines that both sides change in places far apart is merged
//! without a conflict.
//!
//! git-merge(1), "How conflicts are presented": only changes "to the same area" conflict.
//! <https://git-scm.com/docs/git-merge#_how_conflicts_are_presented>
//!
//! Measured with git 2.43.0 and 2.56.1; each command runs with git too when it is installed.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const LINES: usize = 200_001;

fn run(tool: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = match tool {
        "arks" => Command::new(env!("CARGO_BIN_EXE_arks")),
        // arks-oracle: stock git is invoked strictly as a test oracle.
        _ => Command::new("git"),
    };
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    (out.status.code(), text.into_owned())
}

/// The numbers of the lines, with a letter behind the ones that are changed.
fn text(changed: &[(usize, &str)]) -> String {
    let mut lines: Vec<String> = (1..=LINES).map(|n| n.to_string()).collect();
    for (line, letter) in changed {
        lines[line - 1].push_str(letter);
    }
    lines.join("\n") + "\n"
}

#[test]
fn changes_far_apart_are_merged() {
    let (ours, theirs) = ((100, "M"), (LINES - 100, "U"));
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let good = |args: &[&str]| {
        let (code, said) = run("arks", dir, args);
        assert_eq!(code, Some(0), "arks {args:?}: {said}");
        said
    };
    let commit = |changed: &[(usize, &str)], message: &str| {
        fs::write(dir.join("f"), text(changed)).unwrap();
        good(&["add", "f"]);
        good(&["commit", "-q", "-m", message]);
    };
    good(&["init", "-q", "-b", "main"]);
    good(&["config", "core.autocrlf", "false"]);
    commit(&[], "base");
    good(&["checkout", "-q", "-b", "side"]);
    commit(&[theirs], "theirs");
    good(&["checkout", "-q", "main"]);
    commit(&[ours], "ours");
    good(&["branch", "start"]);

    let has_git = Command::new("git").arg("--version").output().is_ok();
    for tool in ["arks", "git"] {
        if tool == "git" && !has_git {
            continue;
        }
        for args in [
            &["merge", "-q", "--no-edit", "side"][..],
            &["cherry-pick", "side"],
            &["rebase", "-q", "side"],
        ] {
            good(&["reset", "-q", "--hard", "start"]);
            let (code, said) = run(tool, dir, args);
            assert_eq!(code, Some(0), "{tool} {args:?}: {said}");
            assert_eq!(good(&["ls-files", "-u"]), "", "{tool} {args:?}");
            let merged = fs::read_to_string(dir.join("f")).unwrap();
            assert!(merged == text(&[ours, theirs]), "{tool} {args:?}");
        }
    }
}
