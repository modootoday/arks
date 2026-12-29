//! `apply --index` with a file that is in the index and not in the work tree (#1586), compared
//! with git.
//! Cite: <https://git-scm.com/docs/git-apply> (`--index`, `--3way`, `--check`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .output()
        .unwrap()
}

fn patch(path: &str, context: &str) -> String {
    format!(
        "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1,7 +1,7 @@\n 1\n 2\n 3\n-4\n+four\n {context}\n 6\n 7\n"
    )
}

/// The exit code, the files and the index after `args` with `patch` as `../p`. `f` and `s/g`
/// are missing unless `before` brings something in their place.
fn result(
    program: &str,
    patch: &str,
    before: fn(&Path),
    args: &[&str],
) -> (Option<i32>, Vec<Option<String>>, String) {
    let outer = TempDir::new().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir_all(dir.join("s")).unwrap();
    let git = |args: &[&str]| {
        let out = run("git", &dir, args);
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    git(&["init", "-q"]);
    git(&["config", "core.autocrlf", "false"]);
    for name in ["f", "s/g", "other"] {
        fs::write(dir.join(name), LINES).unwrap();
        git(&["add", name]);
    }
    git(&["commit", "-qm", "files"]);
    fs::write(outer.path().join("p"), patch).unwrap();
    for name in ["f", "other"] {
        fs::remove_file(dir.join(name)).unwrap();
    }
    fs::remove_dir_all(dir.join("s")).unwrap();
    before(&dir);
    let code = run(program, &dir, args).status.code();
    let files = ["f", "s/g", "other"].map(|name| fs::read_to_string(dir.join(name)).ok());
    (code, files.to_vec(), git(&["ls-files", "-s"]))
}

fn both(patch: &str, before: fn(&Path), args: &[&str]) -> (Option<i32>, Vec<Option<String>>) {
    let as_git = result("git", patch, before, args);
    let ours = result(ARKS, patch, before, args);
    assert_eq!(ours, as_git, "{args:?}\n{patch}");
    (as_git.0, as_git.1)
}

#[test]
fn a_missing_file_comes_back_from_the_index() {
    let fits = patch("f", "5") + &patch("s/g", "5");
    let first_fails = patch("f", "x") + &patch("s/g", "5");
    let last_fails = patch("f", "5") + &patch("s/g", "x");
    for patch in [&fits, &first_fails, &last_fails] {
        for args in [
            &["apply", "--index", "../p"][..],
            &["apply", "--check", "--index", "../p"],
            &["apply", "--index", "--exclude=f", "../p"],
            &["apply", "--index", "--reject", "../p"],
            &["apply", "--index", "--stat", "../p"],
            &["apply", "--cached", "../p"],
            &["apply", "../p"],
        ] {
            both(patch, |_| (), args);
        }
    }
    let (code, files) = both(&fits, |_| (), &["apply", "--index", "../p"]);
    let new = Some(LINES.replace('4', "four"));
    assert_eq!((code, files), (Some(0), vec![new.clone(), new, None]));
    both(&fits, |_| (), &["apply", "--3way", "../p"]);
}

#[test]
fn what_stands_in_its_place_stays() {
    let one = patch("f", "5");
    let index = ["apply", "--index", "../p"];
    both(&one, |dir| fs::create_dir(dir.join("f")).unwrap(), &index);
    both(
        &one,
        |dir| fs::write(dir.join("f"), "own\n").unwrap(),
        &index,
    );
    let below = patch("s/g", "5");
    both(
        &below,
        |dir| fs::write(dir.join("s"), "own\n").unwrap(),
        &index,
    );
}

#[test]
fn it_comes_back_as_a_checkout_writes_it() {
    let one = patch("f", "5");
    let crlf = |dir: &Path| {
        fs::create_dir_all(dir.join(".git/info")).unwrap();
        fs::write(dir.join(".git/info/attributes"), "f eol=crlf\n").unwrap();
    };
    // Git also applies the patch to such a file (#1581).
    for program in ["git", ARKS] {
        let (_, files, _) = result(
            program,
            &one,
            crlf,
            &["apply", "--index", "--check", "../p"],
        );
        assert_eq!(files[0], Some(LINES.replace('\n', "\r\n")), "{program}");
    }
}
