//! A file that a merge writes has the line ends of a file that is checked out.
//! Cite: <https://git-scm.com/docs/gitattributes> (`text`, `eol`),
//! <https://git-scm.com/docs/git-config> (`core.autocrlf`).
//!
//! Each row runs with git too, and the files, the exit code and the state are the same.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let out = Command::new(program)
        .args(["-c", "core.safecrlf=false"])
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) {
    let (code, out) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {out}");
}

/// Nine lines with CR LF, of which the first and the last can have an edit.
fn text(first: &str, last: &str) -> String {
    format!("{first}\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n{last}\r\n")
}

/// `side` changes the first line of `f`, `g` and `h` and has the new file `n`. `main` changes
/// the last line of `f`, the first one of `g` and takes `h` away.
/// `last` changes only the last line of `f`, `topic` that of `h`; `new` changes `k` and has `n`.
/// The commit of `side` is a mail too.
fn repository(setting: &str) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    let write = |name: &str, first: &str, last: &str| {
        fs::write(dir.join(name), text(first, last)).unwrap();
    };
    git(dir, &["init", "-q", "-b", "main"]);
    match setting {
        "core.autocrlf" => git(dir, &["config", "core.autocrlf", "true"]),
        attributes => fs::write(dir.join(".gitattributes"), attributes).unwrap(),
    }
    for name in ["f", "g", "h", "k"] {
        write(name, "1", "9");
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "base"]);
    git(dir, &["checkout", "-q", "-b", "side"]);
    for name in ["f", "g", "h", "k", "n"] {
        write(name, "side", "9");
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "side"]);
    git(dir, &["format-patch", "-q", "-1", "-o", ".git/mails"]);
    let branches = [
        ("new", &["k", "n"][..]),
        ("last", &["f"]),
        ("topic", &["h"]),
    ];
    for (branch, names) in branches {
        git(dir, &["checkout", "-q", "-b", branch, "main"]);
        for name in names {
            match branch {
                "new" => write(name, "side", "9"),
                "topic" => write(name, "1", "topic"),
                _ => write(name, "1", "main"),
            }
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", branch]);
    }
    git(dir, &["checkout", "-q", "main"]);
    write("f", "1", "main");
    write("g", "main", "9");
    git(dir, &["rm", "-q", "h"]);
    git(dir, &["commit", "-q", "-a", "-m", "main"]);
    tmp
}

/// `written`: a line that `f` has afterwards, with its line end.
fn as_git(args: &[&str], written: &str) {
    as_git_on("main", args, written);
}

fn as_git_on(branch: &str, args: &[&str], written: &str) {
    as_git_with(|_| {}, branch, args, written);
}

fn as_git_with(edit: fn(&Path), branch: &str, args: &[&str], written: &str) {
    for setting in ["core.autocrlf", "* text eol=crlf\n"] {
        let [ours, theirs] = [env!("CARGO_BIN_EXE_arks"), "git"].map(|program| {
            let tmp = repository(setting);
            let dir = tmp.path();
            git(dir, &["checkout", "-q", branch]);
            edit(dir);
            let (code, _) = run(program, dir, args);
            let (_, state) = run("git", dir, &["status", "--porcelain"]);
            let files =
                ["f", "g", "h", "k", "n"].map(|name| fs::read_to_string(dir.join(name)).ok());
            (code, state, files)
        });
        assert_eq!(ours, theirs, "{args:?} with {setting}");
        let f = ours.2[0].as_ref().unwrap();
        assert!(f.contains(written), "{args:?} with {setting}");
    }
}

#[test]
fn a_merge_with_conflicts() {
    as_git(&["merge", "-q", "side"], "side\r\n");
}

#[test]
fn a_merge_without_conflict() {
    as_git(
        &["merge", "-q", "--no-edit", "-X", "ours", "side"],
        "side\r\n",
    );
}

/// With this strategy the contents that were merged stay as they are stored.
#[test]
fn a_merge_with_the_strategy_resolve() {
    let merge = ["merge", "-q", "--no-edit", "-s", "resolve", "side"];
    as_git_on("last", &merge, "side\n");
}

/// Contents that were merged stay as they are stored, a file of one side does not.
#[test]
fn a_merge_of_several_branches() {
    as_git_on("last", &["merge", "-q", "side", "topic"], "side\n");
    as_git_on("last", &["merge", "-q", "topic", "side"], "side\n");
}

/// The branch before the one that is refused has changed `h`, which goes back.
#[test]
fn a_merge_of_several_branches_that_is_refused() {
    let edited = |dir: &Path| fs::write(dir.join("f"), text("1", "edit")).unwrap();
    as_git_with(
        edited,
        "last",
        &["merge", "-q", "topic", "side"],
        "edit\r\n",
    );
}

#[test]
fn a_commit_that_is_picked() {
    as_git(&["cherry-pick", "side"], "side\r\n");
}

#[test]
fn a_commit_that_is_reverted() {
    as_git(&["revert", "--no-edit", "HEAD"], "9\r\n");
}

/// The first mail is applied to the files; the second one needs a merge and stops.
#[test]
fn a_mail_that_is_applied() {
    let mail = ".git/mails/0001-side.patch";
    let without = ["am", "-q", "--exclude=g", "--exclude=h", mail];
    as_git(&without, "side\r\n");
    as_git(&["am", "-q", "-3", mail], "side\r\n");
}

#[test]
fn a_branch_that_is_rebased() {
    as_git(&["rebase", "-q", "side"], "side\r\n");
}

#[test]
fn a_pull_that_rebases() {
    as_git_on("last", &["pull", "-q", "--rebase", ".", "new"], "main\r\n");
}
