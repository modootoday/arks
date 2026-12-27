//! End-to-end CLI tests: a command that is started below the top of the work tree works in the
//! same repository to its end, also when it goes to the top or takes its start directory away.
//! Relative names of the repository count from the start. What is expected comes from runs of
//! git, which each case repeats where git is installed.
//!
//! Primary: <https://git-scm.com/docs/git#_options>, <https://git-scm.com/docs/git-rebase>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const NO_VARIABLES: &[(&str, &str)] = &[];

/// Options in front of the command, and variables.
type Way = (
    &'static [&'static str],
    &'static [(&'static str, &'static str)],
);

/// The ways to name the repository from the directory `d`.
const WAYS: [Way; 7] = [
    (&[], NO_VARIABLES),
    (&["--git-dir=../.git", "--work-tree=.."], NO_VARIABLES),
    (&["--work-tree=.."], NO_VARIABLES),
    (&[], &[("GIT_DIR", "../.git"), ("GIT_WORK_TREE", "..")]),
    (&[], &[("GIT_WORK_TREE", "..")]),
    (&["--git-dir=../.git"], &[("GIT_WORK_TREE", "..")]),
    (
        &["-C", "../d", "--git-dir=../.git", "--work-tree=.."],
        NO_VARIABLES,
    ),
];

fn run(program: &str, dir: &Path, variables: &[(&str, &str)], args: &[&str]) -> Output {
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "T");
        command.env(format!("GIT_{role}_EMAIL"), "t@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .envs(variables.iter().copied())
        .output()
        .unwrap()
}

fn ok(program: &str, dir: &Path, args: &[&str]) -> String {
    let out = run(program, dir, NO_VARIABLES, args);
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output().is_ok();
    [Some(ARKS), git.then_some("git")]
        .into_iter()
        .flatten()
        .collect()
}

/// `main` has `a` and `d/f`. `side` has `s` and `gone`, which is one commit after `main`, has
/// nothing: neither has the directory `d`. The hook `post-checkout` tells that it ran at the top; in a
/// linked work tree, where `.git` is a file, it writes nothing.
fn repository() -> TempDir {
    let root = TempDir::new().unwrap();
    let top = root.path();
    ok(ARKS, top, &["init", "-q", "-b", "main"]);
    let commit = |name: &str| {
        fs::write(top.join(name), "1\n").unwrap();
        ok(ARKS, top, &["add", name]);
        ok(ARKS, top, &["commit", "-qm", name]);
    };
    commit("a");
    ok(ARKS, top, &["switch", "-q", "-c", "side"]);
    commit("s");
    ok(ARKS, top, &["switch", "-q", "main"]);
    fs::create_dir(top.join("d")).unwrap();
    commit("d/f");
    ok(ARKS, top, &["switch", "-q", "-c", "gone"]);
    ok(ARKS, top, &["rm", "-q", "d/f"]);
    ok(ARKS, top, &["commit", "-qm", "gone"]);
    ok(ARKS, top, &["switch", "-q", "main"]);
    let hook = top.join(".git/hooks/post-checkout");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(
        &hook,
        "#!/bin/sh\n[ ! -d .git ] || echo \"$3\" >>.git/hook\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    root
}

/// Run `args` in `d` in each way: the command succeeds, `HEAD` is on `branch` at the commit
/// `subject`, and the index and the files are those of it. `hook` is what `post-checkout` wrote.
fn each_way(args: &[&str], branch: &str, subject: &str, files: &str, hook: Option<&str>) {
    for program in programs() {
        for (options, variables) in WAYS {
            let root = repository();
            let top = root.path();
            let all = [options, args].concat();
            let out = run(program, &top.join("d"), variables, &all);
            let case = format!("{program} {variables:?} {all:?}: {out:?}");
            assert_eq!(out.status.code(), Some(0), "{case}");
            let head = ok(ARKS, top, &["symbolic-ref", "--short", "HEAD"]);
            assert_eq!(head, format!("{branch}\n"), "{case}");
            let last = ok(ARKS, top, &["log", "-1", "--format=%s"]);
            assert_eq!(last, format!("{subject}\n"), "{case}");
            assert_eq!(ok(ARKS, top, &["ls-files"]), files, "{case}");
            assert_eq!(ok(ARKS, top, &["status", "--porcelain"]), "", "{case}");
            if hook.is_some() {
                let ran = fs::read_to_string(top.join(".git/hook")).ok();
                assert_eq!(ran.as_deref(), hook, "{case}");
            }
        }
    }
}

#[test]
fn checkout_and_switch_to_a_branch_without_the_start_directory() {
    for command in ["checkout", "switch"] {
        let args = [command, "-q", "side"];
        each_way(&args, "side", "s", "a\ns\n", Some("1\n"));
    }
}

#[test]
fn merge_and_pull_of_a_branch_without_the_start_directory() {
    each_way(&["merge", "-q", "gone"], "main", "gone", "a\n", None);
    each_way(&["pull", "-q", ".", "gone"], "main", "gone", "a\n", None);
}

#[test]
fn reset_hard_to_a_commit_without_the_start_directory() {
    let args = ["reset", "-q", "--hard", "side"];
    each_way(&args, "main", "s", "a\ns\n", None);
}

#[test]
fn rebase_onto_a_branch_without_the_start_directory() {
    for backend in ["--merge", "--apply"] {
        let args = ["rebase", "-q", backend, "side"];
        each_way(&args, "main", "d/f", "a\nd/f\ns\n", None);
    }
}

/// Everything in the start directory goes into the stash.
#[test]
fn stash_from_a_directory_that_is_new() {
    for program in programs() {
        for (options, variables) in WAYS {
            let root = repository();
            let top = root.path();
            ok(ARKS, top, &["switch", "-q", "side"]);
            fs::create_dir_all(top.join("d")).unwrap();
            fs::write(top.join("d/new"), "1\n").unwrap();
            ok(ARKS, top, &["add", "d/new"]);
            let all = [options, &["stash", "-q"]].concat();
            let out = run(program, &top.join("d"), variables, &all);
            let case = format!("{program} {variables:?} {all:?}: {out:?}");
            assert_eq!(out.status.code(), Some(0), "{case}");
            assert_eq!(ok(ARKS, top, &["status", "--porcelain"]), "", "{case}");
            let kept = ok(ARKS, top, &["show", "stash@{0}:d/new"]);
            assert_eq!(kept, "1\n", "{case}");
        }
    }
}

/// The command of `--exec` runs at the top and finds the same repository.
#[test]
fn the_command_of_rebase_works_in_the_same_repository() {
    for program in programs() {
        for (options, variables) in WAYS {
            let root = repository();
            let top = root.path();
            let ask = format!(
                "'{}' log -1 --format=%s >>.git/seen",
                program.replace('\\', "/")
            );
            let args = ["rebase", "-q", "--exec", &ask, "side"];
            let all = [options, &args].concat();
            let out = run(program, &top.join("d"), variables, &all);
            let case = format!("{program} {variables:?} {all:?}: {out:?}");
            assert_eq!(out.status.code(), Some(0), "{case}");
            let seen = fs::read_to_string(top.join(".git/seen")).unwrap();
            assert_eq!(seen, "d/f\n", "{case}");
        }
    }
}

/// A repository, or a linked work tree, that lies in the work tree of another one and is removed
/// while a command works in it: the command must not go on in the outer one.
#[test]
#[cfg_attr(windows, ignore = "a directory in use cannot be removed there")]
fn the_repository_around_one_that_is_removed_is_left_alone() {
    for program in programs() {
        for linked in [false, true] {
            // Also the git directory of the linked work tree.
            for all_of_it in [false, true] {
                removed_by_exec(program, linked, all_of_it);
            }
        }
    }
}

fn removed_by_exec(program: &str, linked: bool, all_of_it: bool) {
    let outer = repository();
    let top = outer.path();
    let inner = top.join("inner");
    if linked {
        let add = ["worktree", "add", "-q", "-b", "other", "inner"];
        ok(ARKS, top, &add);
    } else {
        fs::rename(repository().keep(), &inner).unwrap();
    }
    fs::write(top.join("a"), "staged\n").unwrap();
    ok(ARKS, top, &["add", "a"]);
    let state = || {
        let git_dir = top.join(".git");
        let read = |name: &str| fs::read(git_dir.join(name)).ok();
        let branches = ["for-each-ref", "refs/heads/main", "refs/heads/side"];
        let refs = ok(ARKS, top, &branches);
        let staged = ok(ARKS, top, &["ls-files", "-s"]);
        let left = git_dir.join("rebase-merge").exists();
        (refs, staged, read("HEAD"), read("logs/HEAD"), left)
    };
    let before = state();
    let mut remove = format!("rm -r '{}'", inner.display());
    if linked && all_of_it {
        let git_dir = top.join(".git/worktrees/inner");
        remove = format!("{remove} '{}'", git_dir.display());
    }
    let args = ["rebase", "-q", "--exec", &remove, "side"];
    let out = run(program, &inner.join("d"), NO_VARIABLES, &args);
    let case = format!("{program}, linked {linked}, {remove}: {out:?}");
    assert!(!inner.exists(), "{case}");
    assert_eq!(state(), before, "{case}");
    assert!(!out.status.success(), "{case}");
}

/// The work tree one stands in can be removed, by its path and from its top also as `.`, when it
/// lies in the main work tree and when it lies beside it.
#[test]
#[cfg_attr(windows, ignore = "a directory in use cannot be removed there")]
fn a_linked_work_tree_removes_itself() {
    for (program, beside) in programs().into_iter().flat_map(|p| [(p, false), (p, true)]) {
        for (start, args) in [
            ("inner", &["worktree", "remove", "."][..]),
            ("inner", &["worktree", "remove", "--force", "."]),
            ("inner/d", &["worktree", "remove", "--force", "../../inner"]),
        ] {
            let outer = repository();
            let top = outer.path();
            let elsewhere = TempDir::new().unwrap();
            let around = if beside { elsewhere.path() } else { top };
            let linked = around.join("inner");
            let path = linked.to_str().unwrap();
            ok(ARKS, top, &["worktree", "add", "-q", "-b", "other", path]);
            let out = run(program, &around.join(start), NO_VARIABLES, args);
            let case = format!("{program}, beside {beside}, {args:?}: {out:?}");
            assert_eq!(out.status.code(), Some(0), "{case}");
            assert!(!linked.exists(), "{case}");
            let left = ok(ARKS, top, &["worktree", "list", "--porcelain"]);
            assert_eq!(left.matches("worktree ").count(), 1, "{case}");
            assert_eq!(ok(ARKS, top, &["status", "--porcelain"]), "", "{case}");
        }
    }
}
