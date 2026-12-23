//! `add -N` stages new names and deletions, and no content.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .output()
        .expect("spawn")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run("git", dir, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

/// Status, output, index and what git sees as staged.
fn after(program: &str, args: &[&str]) -> (Option<i32>, String, String, String) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q", "."]);
    for name in ["changed", "deleted", "mode"] {
        fs::write(root.join(name), "1\n").unwrap();
    }
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "1"]);
    fs::write(root.join("changed"), "another\n").unwrap();
    fs::remove_file(root.join("deleted")).unwrap();
    fs::write(root.join("new"), "new\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::Permissions::from_mode(0o755);
        fs::set_permissions(root.join("mode"), mode).unwrap();
    }
    let out = run(program, root, args);
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
        git(root, &["ls-files", "-s"]),
        // Looks for renames, so it reads the blob of the new name.
        git(
            root,
            &[
                "diff",
                "--cached",
                "--name-status",
                "--ita-visible-in-index",
            ],
        ),
    )
}

#[test]
fn add_with_intent_stages_no_content() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skip: no git");
        return;
    }
    for args in [
        &["add", "-N", "."][..],
        &["add", "-N", "-A"],
        &["add", "-N", "changed"],
        &["add", "-N", "deleted"],
        &["add", "-N", "new"],
        &["add", "-N", "changed", "new"],
        &["add", "-N", "mode"],
        &["add", "-N", "-u"],
    ] {
        let got = after(env!("CARGO_BIN_EXE_arks"), args);
        assert_eq!(got, after("git", args), "{args:?} (left: arks)");
    }
}
