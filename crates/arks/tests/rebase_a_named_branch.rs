//! `rebase <upstream> <branch>` goes from HEAD to the new base at once, not to `<branch>` first:
//! only the files that differ between these two are written (git-rebase(1)). Each history runs
//! with git and with arks and has to end the same.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    command.args(args).current_dir(root);
    for role in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{role}_NAME"), "Rebase Tester")
            .env(format!("GIT_{role}_EMAIL"), "rebase@example.com")
            .env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn")
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = run("git", root, args);
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {why}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn commit(root: &Path, file: &str, text: &str) {
    fs::write(root.join(file), text).unwrap();
    git(root, &["add", file]);
    git(root, &["commit", "-qm", file]);
}

/// `behind` is a commit of `up`, `side` has one of its own; HEAD is on `up`, which has another
/// `same` than both.
fn history(root: &Path) {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "maintenance.auto", "false"]);
    git(root, &["config", "core.autocrlf", "false"]);
    commit(root, "kept", "kept\n");
    commit(root, "same", "old\n");
    commit(root, "gone", "only below\n");
    git(root, &["branch", "behind"]);
    git(root, &["switch", "-qc", "side"]);
    commit(root, "own", "own\n");
    git(root, &["switch", "-qc", "up", "main"]);
    git(root, &["rm", "-q", "gone"]);
    commit(root, "same", "new\n");
    let hook = root.join(".git/hooks/post-checkout");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\necho \"$@\" >>.git/hooked\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
}

/// What a user sees of the repository, with the newest entries of the reflog of HEAD.
fn state(root: &Path) -> String {
    let mut all = Vec::new();
    for entry in fs::read_dir(root).unwrap().map(Result::unwrap) {
        let name = entry.file_name().into_string().unwrap();
        if name != ".git" {
            let text = fs::read_to_string(entry.path()).unwrap();
            all.push(format!("{name} {text:?}"));
        }
    }
    all.sort();
    let head = run("git", root, &["symbolic-ref", "-q", "HEAD"]);
    all.push(String::from_utf8(head.stdout).unwrap());
    all.push(git(root, &["log", "--format=%h %s", "HEAD"]));
    all.push(git(
        root,
        &["branch", "--format=%(refname) %(objectname:short)"],
    ));
    all.push(git(root, &["reflog", "-4", "--format=%h %gs", "HEAD"]));
    let before = run("git", root, &["rev-parse", "-q", "--verify", "ORIG_HEAD"]);
    all.push(String::from_utf8(before.stdout).unwrap());
    all.push(git(root, &["status", "--porcelain"]));
    all.push(git(root, &["stash", "list"]));
    all.push(fs::read_to_string(root.join(".git/hooked")).unwrap_or_default());
    for open in ["rebase-merge", "rebase-apply"] {
        all.push(format!("{open} {}", root.join(".git").join(open).exists()));
    }
    all.join("\n")
}

/// Run `args` with git and with arks after `prepare`, and compare the end. `text` is part of what
/// both tell.
fn as_git(prepare: impl Fn(&Path), args: &[&str], code: i32, text: &str) -> TempDir {
    let ends = ["git", ARKS].map(|program| {
        let tmp = TempDir::new().unwrap();
        history(tmp.path());
        prepare(tmp.path());
        let out = run(program, tmp.path(), args);
        let told = [out.stdout, out.stderr].concat();
        let told = String::from_utf8_lossy(&told).into_owned();
        // git 2.43.0 ends with 128 where a hook refuses.
        let ended = out.status.code().filter(|&n| n != 128 || code != 1);
        assert_eq!(ended.unwrap_or(1), code, "{program} {args:?}: {told}");
        assert!(told.contains(text), "{program} {args:?}: {told}");
        (state(tmp.path()), tmp)
    });
    let [(of_git, _), (of_arks, tmp)] = ends;
    assert_eq!(of_arks, of_git, "{args:?}");
    tmp
}

#[test]
fn a_file_that_the_new_base_has_too_is_not_written_again() {
    let ways: [&[&str]; 5] = [
        &["rebase", "up", "behind"],
        &["rebase", "--apply", "up", "behind"],
        &["rebase", "up", "side"],
        &["rebase", "--apply", "up", "side"],
        &["rebase", "--onto", "up", "main", "side"],
    ];
    for args in ways {
        let inode = |root: &Path| fs::metadata(root.join("same")).unwrap().ino();
        let before = std::cell::Cell::new(0);
        let keep = |root: &Path| {
            // A second name keeps the number of the inode from being used again.
            fs::hard_link(root.join("same"), root.join(".git/kept")).unwrap();
            before.set(inode(root));
        };
        let tmp = as_git(keep, args, 0, "");
        assert_eq!(inode(tmp.path()), before.get(), "{args:?}");
    }
}

#[test]
fn a_file_in_the_way_of_the_branch_alone_does_not_stop_the_rebase() {
    let untracked = |root: &Path| fs::write(root.join("gone"), "mine\n").unwrap();
    as_git(untracked, &["rebase", "up", "behind"], 0, "");
    as_git(untracked, &["rebase", "up", "side"], 0, "");
}

#[test]
fn a_file_in_the_way_of_the_new_base_leaves_everything_as_it_was() {
    let in_the_way = |root: &Path| {
        commit(root, "new", "new\n");
        git(root, &["switch", "-qc", "third", "main"]);
        fs::write(root.join("new"), "mine\n").unwrap();
    };
    let text = "error: could not detach HEAD";
    as_git(in_the_way, &["rebase", "up", "side"], 1, text);
    as_git(in_the_way, &["rebase", "up"], 1, text);
    let with_edits = |root: &Path| {
        in_the_way(root);
        fs::write(root.join("same"), "edited\n").unwrap();
    };
    let args = ["rebase", "--autostash", "up", "side"];
    as_git(with_edits, &args, 1, text);
}

#[test]
fn a_branch_with_nothing_to_do_is_only_checked_out() {
    let nothing = |_: &Path| {};
    let text = "Current branch side is up to date.";
    as_git(nothing, &["rebase", "main", "side"], 0, text);
    let edited = |root: &Path| fs::write(root.join("kept"), "edited\n").unwrap();
    let args = ["rebase", "--autostash", "side", "side"];
    as_git(edited, &args, 0, "Applied autostash.");
}

#[test]
fn a_commit_instead_of_a_branch_leaves_head_detached() {
    let nothing = |_: &Path| {};
    for name in ["side^0", "refs/heads/side", "heads/side"] {
        as_git(nothing, &["rebase", "up", name], 0, "");
    }
    let none = "fatal: no such branch/commit 'none'";
    as_git(nothing, &["rebase", "up", "none"], 128, none);
}

#[test]
fn a_hook_that_refuses_leaves_head_where_it_is() {
    let hook = |root: &Path| {
        let hook = root.join(".git/hooks/pre-rebase");
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    };
    as_git(hook, &["rebase", "up", "side"], 1, "refused to rebase");
}
