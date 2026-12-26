//! `rebase --continue` of a rebase that git began (#1551), compared with git.
//! Cite: <https://git-scm.com/docs/git-rebase> (`--continue`, interactive mode).
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, todo: &str, editor: &str, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_SEQUENCE_EDITOR", todo)
        .env("GIT_EDITOR", editor)
        .output()
        .unwrap()
}

/// Git stops in a rebase of three commits with the list that `todo` makes; then the files get
/// new text, and `program` goes on.
fn result(program: &str, todo: &str, editor: &str, files: &[&str]) -> (Option<i32>, String) {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    let git = |args: &[&str]| run("git", dir, todo, editor, args);
    git(&["init", "-q", "-b", "main"]);
    let mut all = String::new();
    for name in ["one", "two", "three", "four"] {
        all = format!("{all}{name}\n");
        fs::write(dir.join("all"), &all).unwrap();
        fs::write(dir.join(name), name).unwrap();
        git(&["add", "all", name]);
        assert!(git(&["commit", "-qm", name]).status.success());
    }
    git(&["rebase", "-i", "HEAD~3"]);
    assert!(dir.join(".git/rebase-merge").is_dir(), "no stop: {todo}");
    for name in files {
        fs::write(dir.join(name), "new\n").unwrap();
        git(&["add", name]);
    }
    let code = run(program, dir, todo, "true", &["rebase", "--continue"]);
    let log = git(&["log", "-p", "--format=%an %ad%n%B"]).stdout;
    let mut log = String::from_utf8_lossy(&log).into_owned();
    let is_stopped = dir.join(".git/rebase-merge").exists();
    log.push_str(&format!("stopped: {is_stopped}"));
    (code.status.code(), log)
}

fn both(todo: &str, editor: &str, files: &[&str]) {
    let as_git = result("git", todo, editor, files);
    assert_eq!(result(ARKS, todo, editor, files), as_git, "{todo}");
}

#[test]
fn what_is_staged_at_an_edit_goes_into_its_commit() {
    both("sed -i.old 1s/pick/edit/", "true", &["two"]);
    both("sed -i.old 1s/pick/edit/", "true", &[]);
    both("sed -i.old 1s/pick/edit/", "true", &["new"]);
    both("sed -i.old 1s/pick/reword/", "false", &["new"]);
}

#[test]
fn a_squash_that_stopped_melds() {
    for step in ["fixup", "squash", "fixup -C", "edit", "reword"] {
        both(
            &format!("sed -i.old -e 2d -e '3s/pick/{step}/'"),
            "true",
            &["all"],
        );
    }
}

/// `w` and `s` change one file in their own way, and `M` merges them, with `t` as a third side
/// when `$OCTOPUS` is set. Git moves it all onto `u` and stops in the merge.
const STOP_IN_A_MERGE: &str = "set -e; git init -q -b main; echo 0 > f; git add f; git commit -qm base
for b in up side third; do git branch $b; done; echo w > f; git commit -qam w
git checkout -q third; echo t > t; git add t; git commit -qm t
git checkout -q side; echo s > f; git commit -qam s; git checkout -q main; echo both > f
[ -z \"$OCTOPUS\" ] || { echo t > t; git add t; }; git add f
merge=$(printf 'M\\n\\nbody\\n' | git commit-tree $(git write-tree) -p main ${OCTOPUS:+-p third} -p side)
git reset -q --hard $merge; echo a > a; git add a; git commit -qm after
git checkout -q up; echo u > u; git add u; git commit -qm u; git checkout -q main
git rebase -q --rebase-merges up > /dev/null 2>&1 && exit 9; test -f .git/MERGE_HEAD";

/// What is there at the end, and whether the next commit is a plain one.
const AFTER: &str = "git log --format='%s|%P|%b|%an|%ad'; git status --porcelain; sed 's/ .merge_file.*//' f
ls .git | grep -E '^MERGE_(HEAD|MSG)|_HEAD$|^rebase' | grep -v ORIG; git symbolic-ref -q HEAD
test -d .git/rebase-merge || { echo n > n; git add n; git commit -qm next; git log -1 --format='%s|%P'; }";

fn sh(program: &str, dir: &Path, octopus: &str, script: &str) -> Output {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut command = Command::new("sh");
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    command
        .args(["-c", script])
        .current_dir(dir)
        .env("P", program)
        .env("OCTOPUS", octopus)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap()
}

/// How `script` ends after such a stop, with `$P` as `program`, and what is there then.
fn after_a_merge(program: &str, octopus: &str, script: &str) -> (Option<i32>, String) {
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    let start = sh("git", dir, octopus, STOP_IN_A_MERGE);
    let said = String::from_utf8_lossy(&start.stderr).into_owned();
    assert!(start.status.success(), "{said}");
    let code = sh(program, dir, octopus, script).status.code();
    let left = sh("git", dir, octopus, AFTER).stdout;
    (code, String::from_utf8_lossy(&left).into_owned())
}

#[test]
fn a_merge_that_stopped_keeps_its_sides() {
    let merge = "echo mine > f; git add f; ";
    for octopus in ["", "1"] {
        for script in [
            &format!("{merge}$P rebase --continue"),
            &format!("{merge}git commit -q --no-edit; $P rebase --continue"),
            &format!("{merge}$P commit -q --no-edit; $P rebase --continue"),
            &format!("{merge}GIT_EDITOR=false $P rebase --continue; $P rebase --continue"),
            &format!("$P rebase --continue; {merge}$P rebase --continue"),
            "$P rebase --continue",
            "$P rebase --skip",
            "$P rebase --abort",
            "$P rebase --quit",
        ] {
            let git = after_a_merge("git", octopus, script);
            assert_eq!(after_a_merge(ARKS, octopus, script), git, "{script}");
            let has_merge = git.1.lines().any(|l| {
                let parents = l.strip_prefix("M|").unwrap_or_default().split('|').next();
                parents.is_some_and(|p| p.contains(' '))
            });
            let keeps = script.contains("--abort") || script.contains("f; ");
            assert_eq!(has_merge, keeps, "{script}: {}", git.1);
        }
    }
}

/// Git makes no merge when nothing differs from HEAD, and forgets the other side.
#[test]
fn a_merge_without_a_change_is_left_out() {
    let script = "git checkout -q --ours f; git add f; $P rebase --continue";
    let git = after_a_merge("git", "", script);
    assert_eq!(after_a_merge(ARKS, "", script), git);
}

/// What `MERGE_HEAD` names is read as on a command line. When a line names no commit, nothing is
/// done; without that, the side would be in no branch.
#[test]
fn a_damaged_file_of_the_sides() {
    let keep = "echo mine > f; git add f; cp .git/MERGE_HEAD .git/side; git rev-parse HEAD";
    for (line, goes_on) in [
        ("cut -c1-20 .git/side", true),
        ("echo side", true),
        ("git rev-parse HEAD~0 side", true),
        (":", true),
        ("cut -c1-3 .git/side", false),
        ("cat .git/side; echo; echo 12345", false),
        ("echo 12345; cat .git/side", false),
        ("echo; cat .git/side", false),
        ("cat .git/side; echo; echo", false),
        ("echo \"$(cat .git/side) side\"", false),
        ("echo 1234567890123456789012345678901234567890", false),
        ("git rev-parse :f", false),
        ("printf '\\377\\n'", false),
    ] {
        let script = format!("{keep}; {{ {line}; }} > .git/MERGE_HEAD; $P rebase --continue");
        let git = after_a_merge("git", "", &script);
        assert_eq!(after_a_merge(ARKS, "", &script), git, "{line}");
        assert_eq!(git.0 == Some(0), goes_on, "{line}: {}", git.1);
        assert_eq!(git.1.starts_with("after|"), goes_on, "{line}: {}", git.1);
        // Nothing was lost: with the file of git it goes on.
        if !goes_on {
            let again = format!("{script}; cp .git/side .git/MERGE_HEAD; $P rebase --continue");
            let git = after_a_merge("git", "", &again);
            assert_eq!(after_a_merge(ARKS, "", &again), git, "{line}");
            assert_eq!(git.0, Some(0), "{line}");
        }
    }
}
