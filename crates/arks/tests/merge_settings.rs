//! End-to-end CLI tests for what the configuration says about a merge: `merge.ff`, `pull.ff`,
//! `branch.<name>.mergeOptions` and the upstream that `merge` takes without a name (#1536), and
//! for `--no-ff` with several heads (#1861).
//!
//! Git behaviour: git-merge(1), git-pull(1) and git-config(1); the messages are those of
//! git 2.43.0.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    let name = "Merge Tester";
    arks_as(name, name, cwd, args)
}

fn arks_as(author: &str, committer: &str, cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", author)
        .env("GIT_AUTHOR_EMAIL", "merge@example.com")
        .env("GIT_COMMITTER_NAME", committer)
        .env("GIT_COMMITTER_EMAIL", "merge@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-config"))
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(o.status.success(), "{args:?} failed: {}", err(&o));
    String::from_utf8_lossy(&o.stdout).trim_end().to_string()
}

fn commit(root: &Path, name: &str) {
    fs::write(root.join(name), format!("{name}\n")).unwrap();
    out(root, &["add", name]);
    out(root, &["commit", "-qm", name]);
}

/// `main` with one commit, and `s` with one more; the branch `start` stays where `main` was.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    commit(&root, "a");
    out(&root, &["branch", "start"]);
    out(&root, &["checkout", "-q", "-b", "s"]);
    commit(&root, "s");
    out(&root, &["checkout", "-q", "main"]);
    (dir, root)
}

fn parents(root: &Path) -> usize {
    let line = out(root, &["log", "-1", "--format=%P"]);
    line.split_whitespace().count()
}

fn message(root: &Path) -> String {
    out(root, &["log", "-1", "--format=%B"])
}

/// Runs `args` on `main` at its first commit; how many parents the new tip has.
fn after(root: &Path, args: &[&str]) -> usize {
    out(root, &["reset", "-q", "--hard", "start"]);
    out(root, args);
    parents(root)
}

const PULL: [&str; 5] = ["pull", "-q", "--no-edit", ".", "s"];

#[test]
fn pull_follows_merge_ff_and_pull_ff_comes_first() {
    let (_dir, root) = repo();
    let with = |settings: &[&str]| {
        let mut args = Vec::new();
        for setting in settings {
            args.extend(["-c", setting]);
        }
        args.extend(PULL);
        after(&root, &args)
    };
    assert_eq!(with(&[]), 1);
    for no in ["false", "FALSE", "no", "0", ""] {
        assert_eq!(with(&[&format!("merge.ff={no}")]), 2, "merge.ff={no}");
        assert_eq!(with(&[&format!("pull.ff={no}")]), 2, "pull.ff={no}");
    }
    assert_eq!(with(&["pull.ff=true", "merge.ff=false"]), 1);
    assert_eq!(with(&["pull.ff=false", "merge.ff=only"]), 2);
    let ff = ["-c", "merge.ff=false", "pull", "-q", "--ff", ".", "s"];
    assert_eq!(after(&root, &ff), 1);
    // What `pull` was told also counts for branches that have diverged.
    out(&root, &["checkout", "-q", "-B", "start", "main~0"]);
    out(&root, &["reset", "-q", "--hard", "s~1"]);
    commit(&root, "v");
    for args in [
        ["-c", "merge.ff=only", "pull", "-q", "--ff", ".", "s"],
        [
            "-c",
            "pull.ff=true",
            "-c",
            "merge.ff=only",
            "pull",
            ".",
            "s",
        ],
    ] {
        out(&root, &args);
        assert_eq!(parents(&root), 2, "{args:?}");
        out(&root, &["reset", "-q", "--hard", "HEAD~1"]);
    }
    out(&root, &["reset", "-q", "--hard", "HEAD~1"]);
    out(&root, &["checkout", "-q", "main"]);

    // A word that means nothing: passed over in `merge.ff`, an error in `pull.ff`.
    for word in ["bogus", "Only", "false "] {
        assert_eq!(with(&[&format!("merge.ff={word}")]), 1, "{word}");
        let bad = arks(&root, &["-c", &format!("pull.ff={word}"), "pull", ".", "s"]);
        assert_eq!(bad.status.code(), Some(128));
        let want = format!("fatal: invalid value for 'pull.ff': '{word}'\n");
        assert_eq!(err(&bad), want);
    }
}

#[test]
fn the_options_of_a_branch_stand_between_merge_ff_and_the_command_line() {
    let (_dir, root) = repo();
    let set = |value: &str| out(&root, &["config", "--", "branch.main.mergeOptions", value]);
    let merge = ["merge", "-q", "--no-edit", "s"];

    // A word that is no option does not count.
    for value in ["--no-ff", " '--no-ff'  start"] {
        set(value);
        assert_eq!(after(&root, &merge), 2, "{value}");
        assert_eq!(after(&root, &PULL), 2, "{value}");
    }
    assert_eq!(after(&root, &["merge", "-q", "--ff", "s"]), 1);
    assert_eq!(after(&root, &["pull", "-q", "--ff", ".", "s"]), 1);
    set("--ff");
    let configured = ["-c", "merge.ff=false", "merge", "-q", "s"];
    assert_eq!(after(&root, &configured), 1);

    set("--no-ff -m 'two words'");
    after(&root, &merge);
    assert_eq!(message(&root), "two words");
    after(&root, &PULL);
    assert_eq!(message(&root), "two words");

    set("--bogus");
    for args in [&merge[..], &["merge", "--abort"], &PULL] {
        let o = arks(&root, args);
        assert_eq!(o.status.code(), Some(129), "{args:?}");
        assert!(err(&o).contains("error: unknown option `bogus'\n"));
    }
    set("--no-ff 'x");
    let o = arks(&root, &merge);
    assert_eq!(o.status.code(), Some(128));
    let want = "fatal: Bad branch.main.mergeoptions string: unclosed quote\n";
    assert_eq!(err(&o), want);
    // Only the branch that is checked out counts.
    out(&root, &["checkout", "-q", "-b", "other", "start"]);
    out(&root, &merge);
    assert_eq!(parents(&root), 1);
}

#[test]
fn merge_without_a_name_takes_the_upstream() {
    let (_dir, root) = repo();
    let said = |args: &[&str]| {
        let o = arks(&root, args);
        assert_eq!(o.status.code(), Some(128), "{args:?}");
        err(&o)
    };
    assert_eq!(
        said(&["merge"]),
        "fatal: No remote for the current branch.\n"
    );
    out(&root, &["config", "branch.main.remote", "."]);
    assert_eq!(
        said(&["merge"]),
        "fatal: No default upstream defined for the current branch.\n"
    );
    out(&root, &["config", "branch.main.merge", "refs/heads/s"]);
    assert_eq!(
        said(&["-c", "merge.defaultToUpstream=false", "merge"]),
        "fatal: No commit specified and merge.defaultToUpstream not set.\n"
    );
    assert_eq!(after(&root, &["merge", "-q"]), 1);
    assert_eq!(after(&root, &["merge", "-q", "--no-ff", "--no-edit"]), 2);
    assert_eq!(message(&root), "Merge branch 'refs/heads/s'");

    // The upstream on a remote is the ref that follows it.
    out(&root, &["reset", "-q", "--hard", "start"]);
    out(&root, &["update-ref", "refs/seen/s", "s"]);
    let spec = "+refs/heads/*:refs/seen/*";
    out(&root, &["config", "remote.o.fetch", spec]);
    out(&root, &["config", "branch.main.remote", "o"]);
    assert_eq!(after(&root, &["merge", "-q"]), 1);
    out(&root, &["checkout", "-q", "--detach"]);
    assert_eq!(said(&["merge"]), "fatal: No current branch.\n");
}

#[test]
fn the_message_names_a_ref_as_it_was_given() {
    let (_dir, root) = repo();
    out(&root, &["update-ref", "refs/remotes/o/s", "s"]);
    out(&root, &["update-ref", "refs/tags/t", "s"]);
    for (name, label) in [
        ("s", "branch 's'"),
        ("s~0", "branch 's'"),
        ("s^0", "commit 's^0'"),
        ("refs/heads/s", "branch 'refs/heads/s'"),
        ("heads/s", "branch 'heads/s'"),
        ("remotes/o/s", "remote-tracking branch 'remotes/o/s'"),
        ("refs/tags/t", "tag 'refs/tags/t'"),
        ("t", "tag 't'"),
    ] {
        after(&root, &["merge", "-q", "--no-ff", "--no-edit", name]);
        assert_eq!(message(&root), format!("Merge {label}"));
    }
    let o = arks(&root, &["merge", "nowhere"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(err(&o), "merge: nowhere - not something we can merge\n");
}

#[test]
fn a_branch_without_commits_starts_at_what_is_merged() {
    let (_dir, root) = repo();
    out(&root, &["checkout", "-q", "-b", "x", "start"]);
    commit(&root, "x");
    out(&root, &["checkout", "-q", "--orphan", "new"]);
    out(&root, &["rm", "-rfq", "."]);
    let head = ["rev-parse", "-q", "--verify", "HEAD"];
    for (args, why) in [
        (
            &["merge", "--no-ff", "s"][..],
            "Non-fast-forward commit does not make sense into an empty head",
        ),
        (
            &["merge", "--squash", "s"],
            "Squash commit into empty head not supported yet",
        ),
        (
            &["merge", "s", "x"],
            "Can merge only exactly one commit into empty head",
        ),
    ] {
        let o = arks(&root, args);
        assert_eq!(o.status.code(), Some(128), "{args:?}");
        assert_eq!(err(&o), format!("fatal: {why}\n"));
        assert!(!arks(&root, &head).status.success(), "{args:?}");
    }
    // `main` is part of `s`, so that is one commit.
    out(&root, &["merge", "main", "s"]);
    assert_eq!(out(&root, &head), out(&root, &["rev-parse", "s"]));
    assert_eq!(fs::read_to_string(root.join("s")).unwrap(), "s\n");
}

#[test]
fn several_heads_keep_the_first_parent_with_no_ff() {
    let (_dir, root) = repo();
    out(&root, &["checkout", "-q", "-b", "x", "start"]);
    commit(&root, "x");
    out(&root, &["checkout", "-q", "main"]);
    assert_eq!(after(&root, &["merge", "-q", "--no-edit", "s", "x"]), 2);
    let no_ff = ["merge", "-q", "--no-edit", "--no-ff", "s", "x"];
    assert_eq!(after(&root, &no_ff), 3);
}

#[test]
fn an_operation_takes_no_other_word() {
    let (_dir, root) = repo();
    for args in [
        ["merge", "--abort", "s"],
        ["merge", "--quit", "s"],
        ["merge", "--continue", "-q"],
    ] {
        let o = arks(&root, &args);
        assert_eq!(o.status.code(), Some(129), "{args:?}");
        let want = format!("fatal: {} expects no arguments\n", args[1]);
        assert!(err(&o).starts_with(&want), "{}", err(&o));
    }
    commit(&root, "v");
    let hint = "hint: Diverging branches can't be fast-forwarded";
    let last = "fatal: Not possible to fast-forward, aborting.\n";
    let o = arks(&root, &["merge", "--ff-only", "s"]);
    assert_eq!(o.status.code(), Some(128));
    assert!(err(&o).starts_with(hint) && err(&o).ends_with(last));
    let quiet = ["-c", "advice.diverging=false", "merge", "--ff-only", "s"];
    assert_eq!(err(&arks(&root, &quiet)), last);
}

/// `main` with the file `v`, beside `s` and `x`.
fn three_branches() -> (TempDir, PathBuf) {
    let (dir, root) = repo();
    out(&root, &["checkout", "-q", "-b", "x", "start"]);
    commit(&root, "x");
    out(&root, &["checkout", "-q", "main"]);
    commit(&root, "v");
    (dir, root)
}

fn state(root: &Path) -> (String, String) {
    let head = out(root, &["rev-parse", "HEAD"]);
    (head, out(root, &["status", "--porcelain"]))
}

#[test]
fn a_merge_without_a_committer_changes_nothing() {
    let (_dir, root) = three_branches();
    let before = state(&root);
    for args in [
        &["merge", "s"][..],
        &["merge", "s", "x"],
        &["merge", "-s", "ours", "s"],
        &["pull", "--no-rebase", ".", "s"],
    ] {
        let o = arks_as("a", "", &root, args);
        assert_eq!(o.status.code(), Some(128), "{args:?}: {}", err(&o));
        assert!(err(&o).contains("ident"), "{args:?}: {}", err(&o));
        assert_eq!(state(&root), before, "{args:?}");
        assert!(!root.join(".git/MERGE_HEAD").exists(), "{args:?}");
    }
    // Nothing to commit, or a fast-forward.
    let nobody = |args: &[&str]| arks_as("", "", &root, args);
    assert!(nobody(&["merge", "--no-ff", "start"]).status.success());
    out(&root, &["checkout", "-q", "start"]);
    assert!(nobody(&["merge", "-q", "s"]).status.success());
}

#[test]
fn a_merge_without_an_author_stays_open() {
    for heads in [&["s"][..], &["s", "x"]] {
        let (_dir, root) = three_branches();
        let head = out(&root, &["rev-parse", "HEAD"]);
        let args = [&["merge", "--no-edit"], heads].concat();
        let o = arks_as("", "c", &root, &args);
        assert_eq!(o.status.code(), Some(128), "{args:?}: {}", err(&o));
        let (now, files) = state(&root);
        assert_eq!(now, head);
        assert!(files.contains("A  s"), "{files}");
        assert!(root.join(".git/MERGE_HEAD").exists(), "{args:?}");
        out(&root, &["commit", "-q", "--no-edit"]);
        let parents = out(&root, &["log", "-1", "--format=%P"]);
        assert_eq!(parents.split(' ').count(), heads.len() + 1);
    }
}
