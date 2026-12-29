//! `pull` in a repository without a commit.
//!
//! Git behaviour: git-pull(1) <https://git-scm.com/docs/git-pull>.

use std::path::Path;
use std::process::{Command, Output};

fn arks(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("none"))
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run arks")
}

fn say(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// `s` has two commits and the branch `old`, `r` has none.
fn two_repositories() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let s = tmp.path().join("s");
    say(tmp.path(), &["init", "-q", "-b", "main", "s"]);
    say(tmp.path(), &["init", "-q", "-b", "main", "r"]);
    for text in ["1", "2"] {
        std::fs::write(s.join("f"), text).unwrap();
        say(&s, &["add", "f"]);
        say(&s, &["commit", "-qm", text]);
        if text == "1" {
            say(&s, &["branch", "old"]);
        }
    }
    tmp
}

#[test]
fn the_branch_starts_at_what_was_pulled() {
    for options in [
        &[][..],
        &["--rebase"],
        &["--no-ff"],
        &["--squash"],
        &["--autostash"],
    ] {
        let tmp = two_repositories();
        let r = tmp.path().join("r");
        std::fs::write(r.join("mine"), "mine").unwrap();
        let args = [&["pull", "-q"], options, &["../s", "main"]].concat();
        say(&r, &args);
        let tip = say(&tmp.path().join("s"), &["rev-parse", "main"]);
        assert_eq!(say(&r, &["rev-parse", "main"]), tip, "{options:?}");
        assert_eq!(std::fs::read_to_string(r.join("f")).unwrap(), "2");
        assert_eq!(say(&r, &["status", "--porcelain"]), "?? mine");
        for log in ["HEAD", "refs/heads/main"] {
            let log = std::fs::read_to_string(r.join(".git/logs").join(log)).unwrap();
            assert!(log.ends_with("\tinitial pull\n"), "{log}");
        }
    }
}

#[test]
fn files_of_the_user_stay() {
    let tmp = two_repositories();
    let r = tmp.path().join("r");
    std::fs::write(r.join("f"), "mine").unwrap();
    let out = arks(&r, &["pull", "-q", "../s", "main"]);
    let text = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("move or remove them before you merge."),
        "{text}"
    );
    say(&r, &["add", "f"]);
    assert_eq!(
        arks(&r, &["pull", "-q", "../s", "main"]).status.code(),
        Some(1)
    );
    let out = arks(&r, &["pull", "-q", "--rebase", "../s", "main"]);
    let text = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(128), "{text}");
    assert!(text.contains("Updating an unborn branch"), "{text}");
    assert_eq!(std::fs::read_to_string(r.join("f")).unwrap(), "mine");
}

/// Other than at a pull into a branch with commits: an ignored file stays, and the pull stops.
#[test]
fn ignored_files_of_the_user_stay() {
    for (mine, staged) in [("f", false), ("d", false), ("f/in", false), ("d", true)] {
        let tmp = two_repositories();
        let (s, r) = (tmp.path().join("s"), tmp.path().join("r"));
        std::fs::create_dir(s.join("d")).unwrap();
        std::fs::write(s.join("d/new"), "new").unwrap();
        say(&s, &["add", "d"]);
        say(&s, &["commit", "-qm", "3"]);
        std::fs::write(r.join(".git/info/exclude"), "f\nd\nin\n").unwrap();
        std::fs::create_dir_all(r.join(mine).parent().unwrap()).unwrap();
        std::fs::write(r.join(mine), "mine").unwrap();
        if staged {
            say(&r, &["add", "-f", mine]);
            std::fs::write(r.join(mine), "edited").unwrap();
        }
        let before = std::fs::read_to_string(r.join(mine)).unwrap();
        let out = arks(&r, &["pull", "-q", "../s", "main"]);
        assert_eq!(out.status.code(), Some(1), "{mine}: {out:?}");
        assert_eq!(std::fs::read_to_string(r.join(mine)).unwrap(), before);
        assert_eq!(std::fs::read_dir(&r).unwrap().count(), 2, "{mine}");
    }
}

/// Refused as by git when the directory it was started in would have to become a file.
#[test]
fn the_start_directory_does_not_become_a_file() {
    for (file, staged, code) in [
        ("f/z", true, 1),
        ("f/z", false, 1),
        ("f", false, 1),
        ("f/a/z", true, 0),
    ] {
        let tmp = two_repositories();
        let r = tmp.path().join("r");
        let s = tmp.path().join("s");
        let start = match file {
            "f" => r.join("f"),
            _ => r.join(file).parent().unwrap().to_path_buf(),
        };
        std::fs::create_dir_all(&start).unwrap();
        if file != "f" {
            std::fs::write(r.join(file), "z").unwrap();
        }
        if staged {
            say(&r, &["add", file]);
        }
        let index = say(&r, &["ls-files", "-s"]);
        let out = arks(&start, &["pull", "-q", s.to_str().unwrap(), "main"]);
        let text = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{file} {staged}: {text}");
        if code == 0 {
            assert_eq!(std::fs::read_to_string(r.join("f")).unwrap(), "2");
            continue;
        }
        let refusal = "error: Refusing to remove the current working directory:\n\tf\n";
        assert_eq!(text.contains(refusal), staged || file == "f", "{text}");
        assert!(start.is_dir(), "{file} {staged}");
        assert_eq!(say(&r, &["ls-files", "-s"]), index, "{file} {staged}");
        assert!(!arks(&r, &["rev-parse", "HEAD"]).status.success());
    }
}

#[test]
fn several_branches_have_no_common_start() {
    let tmp = two_repositories();
    let r = tmp.path().join("r");
    let out = arks(&r, &["pull", "-q", "../s", "old", "main"]);
    let text = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(128), "{text}");
    assert!(
        text.contains("Cannot merge multiple branches into empty head."),
        "{text}"
    );
}

#[test]
fn a_branch_that_cannot_be_read_is_not_a_new_one() {
    for text in ["", "no commit\n"] {
        for options in [&[][..], &["--rebase"], &["--squash"]] {
            let tmp = two_repositories();
            let r = tmp.path().join("r");
            let branch = r.join(".git/refs/heads/main");
            std::fs::create_dir_all(branch.parent().unwrap()).unwrap();
            std::fs::write(&branch, text).unwrap();
            let args = [&["pull", "-q"], options, &["../s", "main"]].concat();
            let out = arks(&r, &args);
            assert!(!out.status.success(), "{text:?} {options:?}: {out:?}");
            assert_eq!(std::fs::read_to_string(&branch).unwrap(), text);
            assert!(!r.join("f").exists(), "{text:?} {options:?}");
            assert!(!r.join(".git/index").exists(), "{text:?} {options:?}");
        }
    }
}

#[test]
fn a_branch_that_names_another_one_starts_that_one() {
    let tmp = two_repositories();
    let r = tmp.path().join("r");
    say(&r, &["symbolic-ref", "refs/heads/main", "refs/heads/other"]);
    say(&r, &["pull", "-q", "../s", "main"]);
    let tip = say(&tmp.path().join("s"), &["rev-parse", "main"]);
    assert_eq!(say(&r, &["rev-parse", "refs/heads/other"]), tip);
    assert_eq!(
        say(&r, &["symbolic-ref", "refs/heads/main"]),
        "refs/heads/other"
    );
    assert_eq!(say(&r, &["status", "--porcelain"]), "");
}
