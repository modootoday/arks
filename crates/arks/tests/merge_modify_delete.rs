//! `merge`: one side changes a file, the other deletes it. The changed version stays in the
//! work tree as it is.
//!
//! git-merge(1), "How to resolve conflicts" and the message of stock git 2.43.0 (host,
//! advisory): "Version <side> of <file> left in tree".
//! <https://git-scm.com/docs/git-merge>
//!
//! Each case runs with stock git too when it is installed.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn command(tool: &str, dir: &Path) -> Command {
    let mut c = match tool {
        "arks" => Command::new(env!("CARGO_BIN_EXE_arks")),
        // arks-oracle: stock git is invoked strictly as a test oracle.
        _ => Command::new("git"),
    };
    c.current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

fn tools() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    if git.is_ok_and(|o| o.status.success()) {
        vec!["arks", "git"]
    } else {
        vec!["arks"]
    }
}

fn arks(dir: &Path, args: &[&str]) -> String {
    let out = command("arks", dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "arks {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn the_changed_version_stays() {
    for (deleted_here, says) in [
        (
            false,
            "CONFLICT (modify/delete): f deleted in side and modified in HEAD.  Version HEAD of f left in tree.",
        ),
        (
            true,
            "CONFLICT (modify/delete): f deleted in HEAD and modified in side.  Version side of f left in tree.",
        ),
    ] {
        for tool in tools() {
            let tmp = TempDir::new().unwrap();
            let r = tmp.path();
            arks(r, &["init", "-q", "-b", "main"]);
            fs::write(r.join("f"), "1\n2\n").unwrap();
            fs::write(r.join("keep"), "k\n").unwrap();
            arks(r, &["add", "f", "keep"]);
            arks(r, &["commit", "-q", "-m", "one"]);
            arks(r, &["branch", "side"]);
            for branch in ["side", "main"] {
                arks(r, &["checkout", "-q", branch]);
                if (branch == "main") == deleted_here {
                    arks(r, &["rm", "-q", "f"]);
                } else {
                    fs::write(r.join("f"), "1\n2\nchanged\n").unwrap();
                    arks(r, &["add", "f"]);
                }
                arks(r, &["commit", "-q", "-m", branch]);
            }
            let out = command(tool, r).args(["merge", "side"]).output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let ctx = format!("{tool}, deleted here: {deleted_here}: {stdout}");
            assert_eq!(out.status.code(), Some(1), "{ctx}");
            assert!(stdout.lines().any(|l| l == says), "{ctx}");
            let file = fs::read_to_string(r.join("f")).unwrap();
            assert_eq!(file, "1\n2\nchanged\n", "{ctx}");
            let unmerged = arks(r, &["ls-files", "-u", "f"]);
            assert_eq!(unmerged.lines().count(), 2, "{ctx}");
        }
    }
}
