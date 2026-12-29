//! `bisect` finds the first bad commit in any history, and its marks work with
//! `--no-checkout`, paths, several good commits and terms.
//!
//! Git behaviour: git-bisect(1); the expected steps were measured with git 2.43.0.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Bisect Tester")
        .env("GIT_AUTHOR_EMAIL", "bisect@example.com")
        .env("GIT_COMMITTER_NAME", "Bisect Tester")
        .env("GIT_COMMITTER_EMAIL", "bisect@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn commit(root: &Path, name: &str) {
    fs::write(root.join(name), "x\n").unwrap();
    fs::write(root.join("last"), format!("{name}\n")).unwrap();
    out(root, &["add", name, "last"]);
    out(root, &["commit", "-qm", name]);
}

fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    (dir, root)
}

/// `c1` to `c8` in one line; `c<n>` adds the file `c<n>`.
fn line() -> (TempDir, PathBuf) {
    let (dir, root) = repo();
    for n in 1..=8 {
        commit(&root, &format!("c{n}"));
    }
    (dir, root)
}

/// `base`, then `s1 s2` on a branch and `m1 m2` on `main`.
fn fork() -> (TempDir, PathBuf) {
    let (dir, root) = repo();
    commit(&root, "base");
    out(&root, &["branch", "side"]);
    commit(&root, "m1");
    commit(&root, "m2");
    out(&root, &["switch", "-q", "side"]);
    for name in ["s1", "s2"] {
        fs::write(root.join(name), "x\n").unwrap();
        out(&root, &["add", name]);
        out(&root, &["commit", "-qm", name]);
    }
    out(&root, &["switch", "-q", "main"]);
    (dir, root)
}

fn subject(root: &Path, rev: &str) -> String {
    out(root, &["log", "-1", "--format=%s", rev]).trim().into()
}

fn bisect_refs(root: &Path) -> Vec<String> {
    let refs = out(
        root,
        &[
            "for-each-ref",
            "--format=%(refname:lstrip=2)",
            "refs/bisect",
        ],
    );
    refs.lines()
        .map(|l| l.split('-').next().unwrap_or(l).to_string())
        .collect()
}

#[test]
fn a_mark_without_a_checkout_is_about_the_commit_to_test() {
    let (_dir, root) = line();
    out(
        &root,
        &["bisect", "start", "--no-checkout", "HEAD", "HEAD~7"],
    );
    assert_eq!(subject(&root, "BISECT_HEAD"), "c4");
    out(&root, &["bisect", "bad"]);
    assert_eq!(subject(&root, "BISECT_HEAD"), "c3");
    out(&root, &["bisect", "good"]);
    assert_eq!(subject(&root, "HEAD"), "c8");
    assert_eq!(subject(&root, "refs/bisect/bad"), "c4");
    out(&root, &["bisect", "reset"]);
    assert!(
        !arks(&root, &["rev-parse", "-q", "--verify", "BISECT_HEAD"])
            .status
            .success()
    );
}

#[test]
fn paths_limit_what_is_tested() {
    let (_dir, root) = line();
    out(
        &root,
        &["bisect", "start", "HEAD", "HEAD~7", "--", "c3", "c6", "c7"],
    );
    assert_eq!(subject(&root, "HEAD"), "c3");
    out(&root, &["bisect", "good"]);
    assert_eq!(subject(&root, "HEAD"), "c6");
    let last = out(&root, &["bisect", "bad"]);
    assert!(
        last.replace('\'', "").contains("is the first bad commit"),
        "{last}"
    );
    assert_eq!(subject(&root, "refs/bisect/bad"), "c6");
}

#[test]
fn paths_that_nothing_touches_end_the_bisect() {
    let (_dir, root) = line();
    let start = arks(&root, &["bisect", "start", "HEAD", "HEAD~3", "--", "c1"]);
    assert_eq!(start.status.code(), Some(4));
    assert_eq!(bisect_refs(&root), Vec::<String>::new());
}

#[test]
fn a_bad_commit_on_a_merged_branch_is_found() {
    let (_dir, root) = fork();
    out(&root, &["merge", "-q", "-m", "M", "side"]);
    commit(&root, "z");
    out(&root, &["bisect", "start", "HEAD", "HEAD~4"]);
    let mut last = String::new();
    for _ in 0..4 {
        let mark = if root.join("s1").exists() {
            "bad"
        } else {
            "good"
        };
        last = out(&root, &["bisect", mark]);
        if last.replace('\'', "").contains("is the first bad commit") {
            break;
        }
    }
    assert!(
        last.replace('\'', "").contains("is the first bad commit"),
        "{last}"
    );
    assert_eq!(subject(&root, "refs/bisect/bad"), "s1");
}

#[test]
fn first_parent_stays_on_the_main_line() {
    let (_dir, root) = fork();
    out(&root, &["merge", "-q", "-m", "M", "side"]);
    commit(&root, "z");
    out(
        &root,
        &["bisect", "start", "--first-parent", "HEAD", "HEAD~4"],
    );
    out(&root, &["bisect", "good"]);
    assert_eq!(subject(&root, "HEAD"), "M");
    let last = out(&root, &["bisect", "bad"]);
    assert!(
        last.replace('\'', "").contains("is the first bad commit"),
        "{last}"
    );
    assert_eq!(subject(&root, "refs/bisect/bad"), "M");
}

#[test]
fn a_merge_base_is_tested_first() {
    let (_dir, root) = fork();
    let start = out(&root, &["bisect", "start", "main", "side"]);
    assert!(start.contains("a merge base must be tested"), "{start}");
    assert_eq!(subject(&root, "HEAD"), "base");
    let bad = arks(&root, &["bisect", "bad"]);
    assert_eq!(bad.status.code(), Some(3));
    out(&root, &["bisect", "reset"]);
    out(&root, &["bisect", "start", "main", "side"]);
    out(&root, &["bisect", "good"]);
    assert_eq!(subject(&root, "HEAD"), "m1");
}

#[test]
fn next_checks_the_commit_out_again() {
    let (_dir, root) = line();
    assert_eq!(arks(&root, &["bisect", "next"]).status.code(), Some(1));
    out(&root, &["bisect", "start", "HEAD", "HEAD~7"]);
    out(&root, &["checkout", "-q", "main"]);
    out(&root, &["bisect", "next"]);
    assert_eq!(subject(&root, "HEAD"), "c4");
    // A change stopped the checkout: the mark counts, `next` goes on.
    fs::write(root.join("last"), "edited\n").unwrap();
    assert_eq!(arks(&root, &["bisect", "bad"]).status.code(), Some(1));
    out(&root, &["checkout", "-q", "last"]);
    out(&root, &["bisect", "next"]);
    assert_eq!(subject(&root, "HEAD"), "c3");
}

#[test]
fn the_two_terms_must_differ() {
    let (_dir, root) = line();
    for terms in [
        &["--term-new=x", "--term-old=x"][..],
        &["--term-old=bad"],
        &["--term-new=good"],
    ] {
        let start = arks(
            &root,
            &[&["bisect", "start"][..], terms, &["HEAD", "HEAD~7"]].concat(),
        );
        assert_eq!(start.status.code(), Some(1), "{terms:?}");
        // As in git, what was recorded until then stays for `reset`.
        out(&root, &["bisect", "reset"]);
        assert_eq!(bisect_refs(&root), Vec::<String>::new());
    }
}

#[test]
fn good_and_bad_the_wrong_way_round() {
    let (_dir, root) = line();
    let start = arks(&root, &["bisect", "start", "HEAD~7", "HEAD"]);
    assert_eq!(start.status.code(), Some(1));
    let text = String::from_utf8_lossy(&start.stderr).into_owned();
    assert!(
        text.replace('\'', "")
            .contains("Maybe you mistook good and bad revs?"),
        "{text}"
    );
}

#[test]
fn several_good_commits_in_one_mark() {
    let (_dir, root) = line();
    out(&root, &["bisect", "start", "HEAD"]);
    out(&root, &["bisect", "good", "HEAD~7", "HEAD~5"]);
    assert_eq!(subject(&root, "HEAD"), "c5");
    assert_eq!(bisect_refs(&root), ["bad", "good", "good"]);
    let two = arks(&root, &["bisect", "bad", "HEAD", "HEAD~1"]);
    assert_eq!(two.status.code(), Some(1));
    let unknown = arks(&root, &["bisect", "good", "HEAD", "nope"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert_eq!(bisect_refs(&root), ["bad", "good", "good"]);
}

#[test]
fn the_refs_have_the_names_of_the_terms() {
    let (_dir, root) = line();
    let start = ["bisect", "start", "--term-new=slow", "--term-old=fast"];
    out(&root, &[&start[..], &["HEAD", "HEAD~7"]].concat());
    assert_eq!(bisect_refs(&root), ["fast", "slow"]);
    out(&root, &["bisect", "fast"]);
    assert_eq!(bisect_refs(&root), ["fast", "fast", "slow"]);
    assert_eq!(arks(&root, &["bisect", "bad"]).status.code(), Some(129));
    out(&root, &["bisect", "reset"]);
    assert_eq!(bisect_refs(&root), Vec::<String>::new());

    out(&root, &["bisect", "start"]);
    out(&root, &["bisect", "new"]);
    out(&root, &["bisect", "old", "HEAD~7"]);
    assert_eq!(bisect_refs(&root), ["new", "old"]);
    assert_eq!(arks(&root, &["bisect", "good"]).status.code(), Some(129));
}

#[test]
fn a_skipped_middle_is_passed_over() {
    let (_dir, root) = line();
    out(&root, &["bisect", "start", "HEAD", "HEAD~2"]);
    assert_eq!(subject(&root, "HEAD"), "c7");
    let skip = arks(&root, &["bisect", "skip"]);
    assert_eq!(skip.status.code(), Some(2));
    let text = String::from_utf8_lossy(&skip.stdout).into_owned();
    assert!(text.contains("We cannot bisect more!"), "{text}");
}

#[cfg(unix)]
mod run {
    use super::*;

    #[test]
    fn ends_with_a_path_limit_and_without_a_checkout() {
        let (_dir, root) = line();
        out(
            &root,
            &["bisect", "start", "HEAD", "HEAD~7", "--", "c3", "c6", "c7"],
        );
        let text = out(&root, &["bisect", "run", "sh", "-c", "! test -f c6"]);
        assert!(
            text.replace('\'', "")
                .ends_with("bisect found first bad commit\n"),
            "{text}"
        );
        assert_eq!(subject(&root, "refs/bisect/bad"), "c6");
        out(&root, &["bisect", "reset"]);

        out(
            &root,
            &["bisect", "start", "--no-checkout", "HEAD", "HEAD~7"],
        );
        let script = format!(
            "! {} cat-file -e BISECT_HEAD:c3 2>/dev/null",
            env!("CARGO_BIN_EXE_arks")
        );
        out(&root, &["bisect", "run", "sh", "-c", &script]);
        assert_eq!(subject(&root, "refs/bisect/bad"), "c3");
        assert_eq!(subject(&root, "HEAD"), "c8");
    }

    #[test]
    fn stops_for_an_exit_code_that_says_nothing() {
        let (_dir, root) = line();
        out(&root, &["bisect", "start", "HEAD", "HEAD~7"]);
        for (code, status) in [("200", 56), ("128", 128), ("126", 1), ("127", 1)] {
            let script = format!("exit {code}");
            let run = arks(&root, &["bisect", "run", "sh", "-c", &script]);
            assert_eq!(run.status.code(), Some(status), "exit {code}");
            assert_eq!(subject(&root, "HEAD"), "c4");
            assert_eq!(bisect_refs(&root), ["bad", "good"]);
        }
        let skips = arks(&root, &["bisect", "run", "sh", "-c", "exit 125"]);
        assert_eq!(skips.status.code(), Some(2));
        // Each of the six commits between the marks was tried once.
        assert_eq!(
            bisect_refs(&root).iter().filter(|r| *r == "skip").count(),
            6
        );
        let text = String::from_utf8_lossy(&skips.stdout).into_owned();
        assert_eq!(text.matches("running 'sh'").count(), 6);
    }
}
