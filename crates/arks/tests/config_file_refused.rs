//! `git config` with a file that it cannot read as it stands. Every row runs with stock Git
//! too, on a copy of its own; output, error, exit code and the files have to be the same.
//! Cite: <https://git-scm.com/docs/git-config#_description>.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Runs the commands one after the other in `root/dir`: exit codes, standard output and
/// standard error, with `root` written as `ROOT`, and the files after them. The directory for
/// temporary files can be reached through a link, and git names some files by the resolved path.
fn run(program: &str, root: &Path, dir: &str, commands: &[&[&str]]) -> String {
    let root = &root.canonicalize().unwrap();
    let mut all = String::new();
    for args in commands {
        let mut command = Command::new(program);
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_CONFIG"] {
            command.env_remove(name);
        }
        let out = command
            .args(
                args.iter()
                    .map(|a| a.replace("ROOT", &root.to_string_lossy())),
            )
            .current_dir(root.join(dir))
            .env("ARKS_PERSONALITY", "git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.join("global"))
            .env("GIT_EDITOR", "true")
            .env("HOME", root)
            .env("LC_ALL", "C")
            .output()
            .unwrap();
        let text =
            |bytes: &[u8]| String::from_utf8_lossy(bytes).replace(&*root.to_string_lossy(), "ROOT");
        all += &format!(
            "{args:?}: {:?}\n{}--\n{}",
            out.status.code(),
            text(&out.stdout),
            text(&out.stderr)
        );
    }
    for name in [
        "r/bad",
        "r/good",
        "r/none",
        "r/dir/bad",
        "global",
        "r/.git/config",
    ] {
        all += &format!(
            "\n== {name}\n{}",
            std::fs::read_to_string(root.join(name)).unwrap_or_default()
        );
    }
    all
}

fn setup(own: &str) -> TempDir {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    std::fs::create_dir_all(root.join("r/dir")).unwrap();
    std::fs::write(root.join("global"), "[g]\n\tx = 1\n").unwrap();
    run("git", root, "r", &[&["init", "-q", "-b", "main"]]);
    let config = root.join("r/.git/config");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text + own).unwrap();
    for (name, text) in [
        ("bad", "[a]\n\tb = 1\n%\n"),
        ("dir/bad", "%\n"),
        ("good", "[a]\n\tb = 1\n"),
        ("includes", "[include]\n\tpath = bad\n"),
        ("includes-dir", "[include]\n\tpath = dir\n"),
        ("includes-nothing", "[a]\n\tb = 1\n[include]\n\tpath\n"),
        ("includes-itself", "[include]\n\tpath = includes-itself\n"),
        ("keys", "k = v\n[a]\n\tb = 1\n"),
        (".git/inc", "[i]\n\tx = 1\n"),
    ] {
        std::fs::write(root.join("r").join(name), text).unwrap();
    }
    temp
}

fn same(own: &str, dir: &str, commands: &[&[&str]]) {
    let (temp, stock) = (setup(own), setup(own));
    let theirs = run("git", stock.path(), dir, commands);
    let ours = run(ARKS, temp.path(), dir, commands);
    assert_eq!(ours, theirs, "{commands:?} in {dir}");
}

#[test]
fn a_named_file() {
    for file in ["bad", "dir", "none", "good"] {
        for action in [
            &["-l"][..],
            &["--show-origin", "-l"],
            &["a.b"],
            &["--get-all", "a.b"],
            &["--get-regexp", "a"],
            &["--get-colorbool", "a.b"],
            &["a.b", "c"],
            &["--add", "a.b", "c"],
            &["--replace-all", "a.b", "c"],
            &["--unset", "a.b"],
            &["--rename-section", "a", "z"],
            &["--remove-section", "a"],
        ] {
            let args: Vec<&str> = ["config", "-f", file]
                .iter()
                .chain(action)
                .copied()
                .collect();
            same("", "r", &[&args]);
        }
    }
    same("", "r", &[&["config", "-f", "bad", "-e"]]);
}

#[test]
fn the_name_of_the_file() {
    for file in ["bad", "../bad", "./bad", "ROOT/r/bad"] {
        same(
            "",
            "r/dir",
            &[
                &["config", "-f", file, "-l"],
                &["config", "-f", file, "a.b", "c"],
            ],
        );
    }
    let own = "[extensions]\n\tworktreeConfig\n[include]\n\tpath = inc\n";
    let set: &[&str] = &["config", "--worktree", "w.x", "1"];
    for dir in ["r", "r/dir", "r/.git", "r/.git/refs"] {
        for place in ["--includes", "--global", "--local", "--no-includes"] {
            same(
                own,
                dir,
                &[&["config", place, "--show-origin", "--show-scope", "-l"]],
            );
        }
    }
    for dir in ["r", "r/dir"] {
        same(
            own,
            dir,
            &[
                set,
                &[
                    "config",
                    "--worktree",
                    "--show-origin",
                    "--show-scope",
                    "-l",
                ],
            ],
        );
        same(
            own,
            dir,
            &[set, &["config", "--show-origin", "--show-scope", "-l"]],
        );
    }
}

#[test]
fn files_that_are_included() {
    for file in [
        "includes",
        "includes-dir",
        "includes-nothing",
        "includes-itself",
    ] {
        for action in [&["-l"][..], &["--includes", "-l"], &["--includes", "a.b"]] {
            let args: Vec<&str> = ["config", "-f", file]
                .iter()
                .chain(action)
                .copied()
                .collect();
            same("", "r", &[&args]);
        }
    }
}

#[test]
fn a_key_before_the_first_section() {
    same(
        "",
        "r",
        &[
            &["config", "-f", "keys", "-l"],
            &["config", "-f", "keys", "--get-regexp", "^k"],
        ],
    );
}

#[test]
fn a_blob() {
    for action in [&["-l"][..], &["a.b"]] {
        for blob in [":bad", ":none"] {
            let args: Vec<&str> = ["config", "--blob", blob]
                .iter()
                .chain(action)
                .copied()
                .collect();
            same("", "r", &[&["add", "bad"], &args]);
        }
    }
}
