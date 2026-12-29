//! `stash pop` and `stash apply` onto a staged change of the same file (#1757), compared with
//! git.
//! Cite: <https://git-scm.com/docs/git-stash> (`pop`, `apply`, `--index`, `--keep-index`).

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

/// `edit 9 x` writes a line of `f`, `write n x` a file; everything else is a command of git.
fn step(dir: &Path, step: &str) {
    let words: Vec<&str> = step.split(' ').collect();
    match words[..] {
        ["edit", line, text] => {
            let old = fs::read_to_string(dir.join("f")).unwrap();
            let line: usize = line.parse().unwrap();
            let new: String = old
                .lines()
                .enumerate()
                .map(|(n, old)| format!("{}\n", if n + 1 == line { text } else { old }))
                .collect();
            fs::write(dir.join("f"), new).unwrap();
        }
        ["write", name, text] => fs::write(dir.join(name), format!("{text}\n")).unwrap(),
        _ => assert_eq!(run("git", dir, &words).0, Some(0), "{step}"),
    }
}

/// The exit code, then the status, the index, the files and the number of entries.
fn result(program: &str, steps: &[&str], args: &[&str]) -> (Option<i32>, Vec<String>) {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    step(dir, "init -q -b main");
    step(dir, "config core.autocrlf false");
    fs::write(dir.join("f"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n").unwrap();
    step(dir, "add f");
    step(dir, "commit -qm f");
    for one in steps {
        step(dir, one);
    }
    let code = run(program, dir, args).0;
    let mut all: Vec<String> = [
        &["status", "--porcelain"][..],
        &["ls-files", "-s"],
        &["stash", "list", "--format=%gd"],
    ]
    .map(|args| run("git", dir, args).1)
    .to_vec();
    for name in ["f", "n"] {
        all.push(format!("{:?}", fs::read_to_string(dir.join(name)).ok()));
    }
    (code, all)
}

fn both(steps: &[&str], code: i32) {
    both_with(steps, code, code);
}

/// `code` is for `pop` and `apply`, `index_code` for `pop --index`: 1 is a conflict, 128 a refusal.
fn both_with(steps: &[&str], code: i32, index_code: i32) {
    let version = run("git", Path::new("."), &["--version"]).1;
    for (args, code) in [
        (&["stash", "pop"][..], code),
        (&["stash", "apply", "-q"], code),
        (&["stash", "pop", "--index"], index_code),
    ] {
        let as_git = result("git", steps, args);
        let ours = result(ARKS, steps, args);
        assert_eq!(ours.1, as_git.1, "{steps:?} {args:?}");
        assert_eq!(ours.0, Some(code), "{steps:?} {args:?}");
        // git 2.43 ends a refusal with 1 as well.
        let is_old = version.contains(" 2.43.");
        let code = if is_old { code.min(1) } else { code };
        assert_eq!(as_git.0, Some(code), "{steps:?} {args:?}");
    }
}

#[test]
fn a_staged_change_in_other_lines_merges() {
    let edit = ["edit 9 edit", "stash push -q"];
    both(&[&edit[..], &["edit 1 staged", "add f"]].concat(), 0);
    both(&[&edit[..], &["edit 9 edit", "add f"]].concat(), 0);
    both(
        &[
            &edit[..],
            &["update-index --chmod=+x f", "checkout -q -- f"],
        ]
        .concat(),
        0,
    );
    let head = ["edit 5 head", "commit -qam head", "edit 1 staged", "add f"];
    both(&[&edit[..], &head].concat(), 0);
    let keep = [
        "edit 1 staged",
        "add f",
        "edit 9 edit",
        "stash push -q --keep-index",
    ];
    both(&keep, 0);
}

#[test]
fn a_staged_change_in_the_same_line_is_a_conflict() {
    let edit = ["edit 9 edit", "stash push -q"];
    both(&[&edit[..], &["edit 9 staged", "add f"]].concat(), 1);
    both(&[&edit[..], &["rm -q f"]].concat(), 1);
    let removed = ["rm -q f", "stash push -q", "edit 1 staged", "add f"];
    both_with(&removed, 1, 128);
    let keep = [
        "edit 9 staged",
        "add f",
        "edit 9 edit",
        "stash push -q --keep-index",
    ];
    both(&keep, 1);
    let new = ["write n a", "add n", "stash push -q", "write n b", "add n"];
    for args in [&["stash", "pop"][..], &["stash", "apply"]] {
        assert_eq!(result(ARKS, &new, args), result("git", &new, args));
    }
}

/// A path that keeps its staged state is not touched, so an edit in it is no obstacle.
#[test]
fn an_edit_where_the_staged_state_stays_is_no_obstacle() {
    let of_a_path = [
        "write n a",
        "add n",
        "commit -qm n",
        "edit 9 staged",
        "add f",
        "edit 9 edit",
        "write n b",
        "stash push -q -- n",
    ];
    both(&of_a_path, 0);
    let staged = ["edit 9 staged", "stash push -q", "edit 9 staged"];
    both(&[&staged[..], &["add f", "edit 9 edit"]].concat(), 0);
    let more = ["edit 1 staged", "add f", "edit 5 edit"];
    both(&[&staged[..], &more].concat(), 0);
    let gone = [
        "write n a",
        "add n",
        "commit -qm n",
        "rm -q --cached f",
        "write n b",
        "stash push -q -- n",
    ];
    both(&gone, 0);
}

#[test]
fn an_edit_that_is_not_staged_is_kept() {
    let edit = ["edit 9 edit", "stash push -q"];
    let more = ["edit 1 staged", "add f", "edit 5 more"];
    both(&[&edit[..], &more].concat(), 128);
    both(&[&edit[..], &["rm -q --cached f"]].concat(), 128);
}
