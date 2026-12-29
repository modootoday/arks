//! A merge whose commit is refused by a hook, by the editor or for an empty message stays in
//! progress (#1493), compared with git.
//! Cite: <https://git-scm.com/docs/git-merge>, <https://git-scm.com/docs/githooks>.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const REFUSED: &str = "Not committing merge; use 'git commit' to complete the merge.";

struct Repo {
    _outer: TempDir,
    dir: std::path::PathBuf,
}

/// Runs `program` and gives its exit code and the last line that it writes to standard error.
fn run(program: &str, dir: &Path, editor: Option<&str>, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    for name in ["ARKS_EDITOR", "GIT_EDITOR", "VISUAL", "EDITOR"] {
        command.env_remove(name);
    }
    if let Some(editor) = editor {
        command.env("GIT_EDITOR", editor);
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
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    let last = text.lines().last().unwrap_or_default().to_owned();
    (out.status.code(), last)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `main` and `side` have one commit each after the first one.
fn repo(hooks: &[(&str, &str)]) -> Repo {
    let outer = TempDir::new().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir(&dir).unwrap();
    let ok = |args: &[&str]| assert_eq!(run("git", &dir, None, args).0, Some(0), "{args:?}");
    ok(&["init", "-q", "-b", "main"]);
    let commit = |name: &str| {
        fs::write(dir.join(name), name).unwrap();
        ok(&["add", name]);
        ok(&["commit", "-qm", name]);
    };
    commit("base");
    ok(&["checkout", "-qb", "side"]);
    commit("side");
    ok(&["checkout", "-q", "main"]);
    commit("main");
    fs::create_dir_all(dir.join(".git/hooks")).unwrap();
    for (name, body) in hooks {
        let path = dir.join(".git/hooks").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    Repo { _outer: outer, dir }
}

/// HEAD with its parents and its message, the state of a merge, and what the hooks wrote.
fn state(dir: &Path) -> Vec<String> {
    let mut all = vec![
        git(dir, &["log", "-1", "--format=%H %P%n%B"]),
        git(dir, &["status", "--porcelain"]),
    ];
    for name in [
        "MERGE_HEAD",
        "MERGE_MODE",
        "MERGE_MSG",
        "SQUASH_MSG",
        "seen",
    ] {
        let text = fs::read_to_string(dir.join(".git").join(name));
        all.push(format!("{name}: {:?}", text.ok()));
    }
    all
}

/// Both do the same. Gives the exit code, the last line and the state.
fn both(
    hooks: &[(&str, &str)],
    editor: Option<&str>,
    args: &[&str],
) -> (Option<i32>, String, Vec<String>) {
    let [as_git, ours] = ["git", ARKS].map(|program| {
        let repo = repo(hooks);
        let (code, last) = run(program, &repo.dir, editor, args);
        (code, last, state(&repo.dir))
    });
    assert_eq!(
        (ours.0, &ours.2),
        (as_git.0, &as_git.2),
        "{args:?} {hooks:?}"
    );
    if as_git.1 == REFUSED {
        assert_eq!(ours.1, REFUSED, "{args:?} {hooks:?}");
    }
    as_git
}

fn refused(hooks: &[(&str, &str)], editor: Option<&str>, args: &[&str]) {
    let (code, last, state) = both(hooks, editor, args);
    assert_eq!((code, last.as_str()), (Some(1), REFUSED), "{args:?}");
    assert!(state[2].contains("Some"), "{args:?}: {state:?}");
}

#[test]
fn a_hook_that_refuses_leaves_the_merge_in_progress() {
    let no = [("commit-msg", "echo more >>$1; exit 1")];
    refused(&no, None, &["merge", "--no-edit", "side"]);
    refused(&no, None, &["merge", "--no-edit", "--no-ff", "side"]);
    refused(&no, None, &["merge", "--signoff", "-m", "own\n# x", "side"]);
    refused(
        &no,
        None,
        &["merge", "--cleanup=verbatim", "-m", "own", "side"],
    );
    refused(
        &[("pre-merge-commit", "exit 1")],
        None,
        &["merge", "--no-edit", "--signoff", "side"],
    );
    let no = [("prepare-commit-msg", "echo $2 >>$1; exit 1")];
    refused(&no, None, &["merge", "--no-edit", "--signoff", "side"]);
    let empties = [("commit-msg", ": >$1")];
    refused(&empties, None, &["merge", "--no-edit", "side"]);
    let no = [("commit-msg", "exit 1")];
    both(&no, None, &["merge", "--no-edit", "--no-verify", "side"]);
}

#[test]
fn an_editor_that_fails_leaves_the_merge_in_progress() {
    refused(&[], Some("false"), &["merge", "--edit", "side"]);
    refused(
        &[],
        Some("false"),
        &["merge", "--edit", "--signoff", "-m", "w", "side"],
    );
    refused(&[], Some("sh -c 'echo >$0'"), &["merge", "--edit", "side"]);
    refused(
        &[],
        None,
        &["-c", "core.editor=false", "merge", "--edit", "side"],
    );
    refused(&[], None, &["merge", "-m", "", "side"]);
}

#[test]
fn the_message_goes_through_the_same_steps() {
    let see = "sh -c 'cat $0 >.git/seen; echo own >>$0; echo \"#c\" >>$0'";
    for cleanup in ["default", "strip", "whitespace", "verbatim", "scissors"] {
        let cleanup = format!("--cleanup={cleanup}");
        both(&[], Some(see), &["merge", "--edit", &cleanup, "side"]);
        let hook = [(
            "commit-msg",
            "cat $1 >.git/seen; printf '\\n\\n# x \\n\\n' >>$1",
        )];
        both(&hook, None, &["merge", "--no-edit", &cleanup, "side"]);
    }
    let hook = [("prepare-commit-msg", "cat $1 >.git/seen; echo $2 >>$1")];
    both(&hook, None, &["merge", "--no-edit", "--signoff", "side"]);
    both(
        &hook,
        Some("true"),
        &["merge", "--edit", "--signoff", "side"],
    );
    both(&[], None, &["merge", "--signoff", "--no-commit", "side"]);
    for text in ["own", "own\n", "own\n\n", "\nown \n\n\nX-By: a\n"] {
        for cleanup in ["--cleanup=default", "--cleanup=verbatim"] {
            let given = ["merge", "--no-edit", cleanup, "-m", text, "side"];
            both(&hook, None, &given);
            both(&[("commit-msg", "exit 1")], None, &given);
            both(
                &hook,
                None,
                &[&["merge", "--signoff"], &given[1..]].concat(),
            );
            both(
                &[],
                None,
                &[&["merge", "--no-commit"], &given[1..]].concat(),
            );
        }
        let given = ["merge", "--edit", "--signoff", "-m", text, "side"];
        both(&hook, Some("true"), &given);
    }
}

#[test]
fn a_commit_completes_the_refused_merge() {
    let [as_git, ours] = ["git", ARKS].map(|program| {
        let repo = repo(&[("commit-msg", "exit 1")]);
        run(program, &repo.dir, None, &["merge", "--no-edit", "side"]);
        fs::remove_file(repo.dir.join(".git/hooks/commit-msg")).unwrap();
        let code = run(program, &repo.dir, None, &["commit", "--no-edit"]).0;
        (code, state(&repo.dir))
    });
    assert_eq!(ours, as_git);
    let head = as_git.1[0].lines().next().unwrap();
    assert_eq!(head.split(' ').count(), 3, "two parents: {head}");
}

#[test]
fn post_merge_runs_after_a_squash() {
    let hook = [("post-merge", "echo $1 >>.git/seen")];
    let (_, _, state) = both(&hook, None, &["merge", "--squash", "side"]);
    assert_eq!(state.last().unwrap(), "seen: Some(\"1\\n\")");
    both(&hook, None, &["merge", "--no-commit", "side"]);
    both(&hook, None, &["merge", "--no-edit", "side"]);
    both(&hook, None, &["merge", "--squash", "-s", "ours", "side"]);
}
