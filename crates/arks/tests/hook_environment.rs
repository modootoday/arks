//! What the hook of a user finds in its environment (#1166, #1187), and an empty `GIT_DIR`
//! or `GIT_WORK_TREE` (#1188).
//!
//! Git behaviour: githooks(5) and git(1); the values and messages are those of git 2.43.0
//! and 2.56.1. The hooks are scripts with modes, so these tests are for Unix only.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use tempfile::TempDir;

/// Variables of the environment, with their values.
type Vars = Vec<(&'static str, &'static str)>;

struct Place {
    _dir: TempDir,
    /// The parent directory of the repository `r`, without symbolic links.
    top: PathBuf,
}

impl Place {
    /// A repository `r` with the files `a` and `sub/b` and a branch `s` beside `main`.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let top = dir.path().canonicalize().unwrap();
        fs::create_dir_all(top.join("r/sub")).unwrap();
        let here = Self { _dir: dir, top };
        here.ok("r", "init -q -b main");
        fs::write(here.top.join("r/a"), "a\n").unwrap();
        fs::write(here.top.join("r/sub/b"), "b\n").unwrap();
        here.ok("r", "add a sub/b");
        here.ok("r", "commit -qm one");
        here.ok("r", "checkout -q -b s");
        here.ok("r", "commit -q --allow-empty -m s");
        here.ok("r", "checkout -q main");
        here
    }

    fn command(&self, cwd: &str, envs: &[(&str, &str)], line: &str) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_PREFIX", "GIT_INDEX_FILE"] {
            command.env_remove(name);
        }
        command
            .args(line.split_whitespace())
            .current_dir(self.top.join(cwd))
            .env("HOME", &self.top)
            .env("XDG_CONFIG_HOME", self.top.join("none"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Hook Tester")
            .env("GIT_AUTHOR_EMAIL", "hook@example.com")
            .env("GIT_COMMITTER_NAME", "Hook Tester")
            .env("GIT_COMMITTER_EMAIL", "hook@example.com")
            .env("ARKS_PERSONALITY", "git")
            .env("ARKS", env!("CARGO_BIN_EXE_arks"))
            .env("LOG", self.top.join("log"));
        for (name, value) in envs {
            command.env(name, value.replace("TOP", &self.shown()));
        }
        command.output().expect("spawn arks")
    }

    fn shown(&self) -> String {
        self.top.display().to_string()
    }

    fn ok(&self, cwd: &str, line: &str) -> String {
        let out = self.command(cwd, &[], line);
        assert!(out.status.success(), "{line}: {}", err(&out));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn hook(&self, name: &str, body: &str) {
        let dir = self.top.join("r/.git/hooks");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn no_hook(&self, name: &str) {
        fs::remove_file(self.top.join("r/.git/hooks").join(name)).unwrap();
    }

    /// What the hooks wrote since the last time, with `TOP` for the path of the parent.
    fn log(&self) -> String {
        let log = fs::read_to_string(self.top.join("log")).unwrap_or_default();
        let _ = fs::remove_file(self.top.join("log"));
        log.replace(&self.shown(), "TOP")
    }
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

const TELL: &str = r#"echo "$(pwd -P) dir=${GIT_DIR-no} tree=${GIT_WORK_TREE-no} prefix=${GIT_PREFIX-no} index=${GIT_INDEX_FILE-no} $1" >>"$LOG""#;

#[test]
fn a_hook_gets_the_variables_that_git_sets() {
    let place = Place::new();
    place.ok("r", "worktree add -q -b lw ../lw");
    fs::create_dir_all(place.top.join("lw/d")).unwrap();
    place.hook("commit-msg", TELL);
    fs::create_dir_all(place.top.join("o")).unwrap();
    std::os::unix::fs::symlink("o", place.top.join("ol")).unwrap();
    let from_o = "TOP/o/../r/.git";
    let lw = "dir=TOP/r/.git/worktrees/lw tree=no";
    let lw_files = "TOP/r/.git/worktrees/lw/index TOP/r/.git/worktrees/lw/COMMIT_EDITMSG";
    let whole = "index=TOP/r/.git/index TOP/r/.git/COMMIT_EDITMSG";
    let short = "index=.git/index .git/COMMIT_EDITMSG";
    let up = "index=../.git/index ../.git/COMMIT_EDITMSG";
    let dir = ("GIT_DIR", "TOP/r/.git");
    let tree = ("GIT_WORK_TREE", "TOP/r");
    let index = ("GIT_INDEX_FILE", ".git/index");
    // Where, the environment, the options before the command, and what the hook sees.
    #[rustfmt::skip]
    let rows: Vec<(&str, Vars, &str, String)> = vec![
        ("r", vec![], "", format!("TOP/r dir=no tree=no prefix= {short}")),
        ("r/sub", vec![], "", format!("TOP/r dir=no tree=no prefix=sub/ {short}")),
        (".", vec![], "-C r", format!("TOP/r dir=no tree=no prefix= {short}")),
        ("r", vec![("GIT_PREFIX", "x/")], "", format!("TOP/r dir=no tree=no prefix= {short}")),
        ("r", vec![index], "", format!("TOP/r dir=no tree=no prefix= {short}")),
        ("r", vec![], "--git-dir=.git", format!("TOP/r dir=.git tree=no prefix= {short}")),
        ("r", vec![("GIT_DIR", ".git")], "", format!("TOP/r dir=.git tree=no prefix= {short}")),
        ("r", vec![dir], "", format!("TOP/r dir=TOP/r/.git tree=no prefix= {whole}")),
        ("r", vec![dir, tree], "", format!("TOP/r dir=TOP/r/.git tree=. prefix= {whole}")),
        ("r", vec![], "--work-tree=.", format!("TOP/r dir=.git tree=. prefix= {short}")),
        ("r/sub", vec![], "--work-tree=..", format!("TOP/r dir=TOP/r/.git tree=. prefix=sub/ {whole}")),
        ("r/sub", vec![], "--git-dir=../.git --work-tree=..", format!("TOP/r dir=TOP/r/.git tree=. prefix=sub/ {whole}")),
        ("r/sub", vec![], "--git-dir=../.git", format!("TOP/r/sub dir=../.git tree=no prefix= {up}")),
        (".", vec![], "--git-dir=r/.git --work-tree=r", format!("TOP/r dir=.git tree=. prefix= {short}")),
        (".", vec![dir, tree], "", format!("TOP/r dir=TOP/r/.git tree=. prefix= {whole}")),
        ("o", vec![dir, tree], "", format!("TOP/r dir=TOP/r/.git tree=. prefix= {whole}")),
        ("o", vec![("GIT_DIR", "../r/.git"), ("GIT_WORK_TREE", "../r")], "", format!("TOP/r dir={from_o} tree=. prefix= index={from_o}/index {from_o}/COMMIT_EDITMSG")),
        ("o", vec![], "--git-dir=../r/.git --work-tree=../r", format!("TOP/r dir={from_o} tree=. prefix= index={from_o}/index {from_o}/COMMIT_EDITMSG")),
        ("o", vec![("GIT_DIR", "../r/.git")], "", "TOP/o dir=../r/.git tree=no prefix= index=../r/.git/index ../r/.git/COMMIT_EDITMSG".to_string()),
        ("ol", vec![("GIT_DIR", "../r/.git"), ("GIT_WORK_TREE", "../r")], "", format!("TOP/r dir={from_o} tree=. prefix= index={from_o}/index {from_o}/COMMIT_EDITMSG")),
        (".", vec![("GIT_DIR", "r/../r/.git"), tree], "", "TOP/r dir=../r/.git tree=. prefix= index=../r/.git/index ../r/.git/COMMIT_EDITMSG".to_string()),
        (".", vec![("GIT_DIR", "o/../r/.git"), tree], "", format!("TOP/r dir={from_o} tree=. prefix= index={from_o}/index {from_o}/COMMIT_EDITMSG")),
        ("r", vec![("GIT_DIR", "./.git")], "", "TOP/r dir=./.git tree=no prefix= index=./.git/index .git/COMMIT_EDITMSG".to_string()),
        ("lw", vec![], "", format!("TOP/lw {lw} prefix= index={lw_files}")),
        ("lw/d", vec![], "", format!("TOP/lw {lw} prefix=d/ index={lw_files}")),
        ("lw", vec![], "--git-dir=.git", format!("TOP/lw {lw} prefix= index={lw_files}")),
    ];
    for (cwd, envs, options, seen) in rows {
        let line = format!("{options} commit -q --allow-empty -m m");
        let out = place.command(cwd, &envs, &line);
        let what = format!("{cwd} {envs:?} {options}");
        assert_eq!(out.status.code(), Some(0), "{what}: {}", err(&out));
        assert_eq!(place.log(), format!("{seen}\n"), "{what}");
    }
}

#[test]
fn a_configured_work_tree_is_named_to_the_hook() {
    let place = Place::new();
    place.hook("post-checkout", TELL);
    fs::create_dir_all(place.top.join("w/d")).unwrap();
    fs::copy(place.top.join("r/a"), place.top.join("w/a")).unwrap();
    for (tree, cwd, options, seen) in [
        ("../../w", "r", "", "TOP/w dir=TOP/r/.git tree=no prefix="),
        (
            "../../w",
            "w",
            "--git-dir=../r/.git",
            "TOP/w dir=../r/.git tree=no prefix=",
        ),
        (
            "../../w",
            "w/d",
            "--git-dir=../../r/.git",
            "TOP/w dir=TOP/r/.git tree=no prefix=d/",
        ),
        ("..", "r", "", "TOP/r dir=.git tree=no prefix="),
        (
            "..",
            "r/sub",
            "",
            "TOP/r dir=TOP/r/.git tree=no prefix=sub/",
        ),
    ] {
        place.ok("r", &format!("config core.worktree {tree}"));
        let out = place.command(cwd, &[], &format!("{options} checkout -q -B z"));
        assert_eq!(out.status.code(), Some(0), "{cwd} {options}: {}", err(&out));
        let log = place.log();
        // Only the hooks around a commit are told of the index.
        let seen = format!("{seen} index=no ");
        assert!(log.starts_with(&seen), "{cwd} {options}: {log}");
    }
}

/// The caller has named the repository, so a hook of git commits there from another one too.
#[test]
fn the_repository_that_the_caller_named_counts_in_the_hook() {
    for (dir, tree) in [("TOP/r/.git", "TOP/r"), ("../r/.git", "../r")] {
        let place = Place::new();
        fs::create_dir_all(place.top.join("o")).unwrap();
        place.ok("o", "init -q -b main");
        place.ok("o", "commit -q --allow-empty -m other");
        let commit = "cd ../o && \"$ARKS\" commit -q --no-verify --allow-empty -m hook";
        place.hook("pre-commit", &format!("#!/bin/sh\n{commit}\n"));
        fs::write(place.top.join("r/a"), "2\n").unwrap();
        place.ok("r", "add a");
        let envs = [("GIT_DIR", dir), ("GIT_WORK_TREE", tree)];
        let out = place.command("o", &envs, "commit -qm user");
        assert_eq!(out.status.code(), Some(1), "{dir}: {}", err(&out));
        let subjects = |r: &str| place.ok(r, "log --format=%s").replace('\n', " ");
        assert_eq!(subjects("r"), "hook one ", "{dir}");
        assert_eq!(subjects("o"), "other ", "{dir}");
    }
}

/// The hook acts on the repository that it goes to, and not on the one of the commit.
#[test]
fn a_hook_works_in_another_repository() {
    let place = Place::new();
    fs::create_dir_all(place.top.join("o")).unwrap();
    place.ok("o", "init -q -b main");
    fs::write(place.top.join("o/new"), "n\n").unwrap();
    let inner = r#"cd "$HOME/o" && "$ARKS" add new && "$ARKS" commit -q -m inner &&
"$ARKS" rev-parse --show-toplevel >>"$LOG""#;
    place.hook("post-commit", inner);
    fs::write(place.top.join("r/a"), "2\n").unwrap();
    place.ok("r/sub", "commit -q -a -m two");
    assert_eq!(place.log(), "TOP/o\n");
    let log = place.ok("o", "log --format=%s --name-only");
    assert_eq!(log, "inner\n\nnew\n");
    assert_eq!(place.ok("r", "log --format=%s"), "two\none\n");
    place.no_hook("post-commit");
    fs::write(place.top.join("o/more"), "n\n").unwrap();
    place.ok(".", "init -q --bare p");
    for (hook, line) in [
        ("post-checkout", "checkout -q -b y"),
        ("post-merge", "merge -q --no-ff -m m s"),
        ("pre-push", "push -q ../p main"),
    ] {
        place.hook(hook, r#""$ARKS" -C "$HOME/o" status -s >>"$LOG""#);
        place.ok("r", line);
        assert_eq!(place.log(), "?? more\n", "{hook}");
        place.no_hook(hook);
    }
}

/// githooks(5): before a hook works in another repository, it unsets the variables that
/// `rev-parse --local-env-vars` lists. In a linked work tree `GIT_DIR` is one of them.
#[test]
fn a_hook_can_unset_what_names_its_repository() {
    let place = Place::new();
    let names = place.ok(".", "rev-parse --local-env-vars");
    #[rustfmt::skip]
    let expected = [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_CONFIG", "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT", "GIT_OBJECT_DIRECTORY", "GIT_DIR", "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE", "GIT_GRAFT_FILE", "GIT_INDEX_FILE", "GIT_NO_REPLACE_OBJECTS",
        "GIT_REPLACE_REF_BASE", "GIT_PREFIX", "GIT_SHALLOW_FILE", "GIT_COMMON_DIR",
    ];
    assert_eq!(names.lines().collect::<Vec<_>>(), expected);
    let both = place.ok("r", "rev-parse --local-env-vars --show-prefix");
    assert_eq!(both, format!("{names}\n"));
    fs::create_dir_all(place.top.join("o")).unwrap();
    place.ok("o", "init -q -b main");
    fs::write(place.top.join("o/new"), "n\n").unwrap();
    place.ok("r", "worktree add -q -b lw ../lw");
    let inner = r#"unset $("$ARKS" rev-parse --local-env-vars)
"$ARKS" -C "$HOME/o" status -s >>"$LOG""#;
    place.hook("pre-commit", inner);
    for cwd in ["r", "lw"] {
        place.ok(cwd, "commit -q --allow-empty -m m");
        assert_eq!(place.log(), "?? new\n", "{cwd}");
    }
}

/// `-a` and paths: every hook before the commit sees the index of that commit.
#[test]
fn the_hooks_of_a_commit_see_its_index() {
    let place = Place::new();
    let names = r#"echo "${0##*/} $GIT_INDEX_FILE: $("$ARKS" diff --cached --name-only | tr '\n' ' ')" >>"$LOG""#;
    for hook in [
        "pre-commit",
        "prepare-commit-msg",
        "commit-msg",
        "post-commit",
    ] {
        place.hook(hook, names);
    }
    let change = |text: &str| {
        fs::write(place.top.join("r/a"), text).unwrap();
        fs::write(place.top.join("r/sub/b"), text).unwrap();
    };
    change("22\n");
    place.ok("r/sub", "commit -q -m m ../a");
    let log = place.log();
    let mut lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.pop(), Some("post-commit .git/index: "), "{log}");
    assert_eq!(lines.len(), 3, "{log}");
    for line in lines {
        // An index of its own, with its whole path.
        assert!(line.contains(" TOP/r/.git/"), "{line}");
        assert!(line.ends_with(": a "), "{line}");
        assert!(!line.contains(".git/index: "), "{line}");
    }
    assert_eq!(place.ok("r", "status -s"), " M sub/b\n");
    change("333\n");
    place.ok("r", "commit -q -a -m m");
    let log = place.log();
    let before = log.lines().filter(|l| !l.starts_with("post-commit"));
    let seen: Vec<&str> = before.filter(|l| l.ends_with(": a sub/b ")).collect();
    assert_eq!(seen.len(), 3, "{log}");
    // What a later hook stages in the index for some paths goes away with that index.
    change("4444\n");
    place.hook("prepare-commit-msg", r#"echo n >n; "$ARKS" add n"#);
    place.ok("r", "commit -q -m m a");
    assert_eq!(place.ok("r", "status -s"), " M sub/b\n?? n\n");
    for entry in fs::read_dir(place.top.join("r/.git")).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let left = name.ends_with(".lock") || name.contains("-index-");
        assert!(!left, "{name}");
    }
}

#[test]
fn a_hook_that_refuses_has_said_why() {
    let place = Place::new();
    let commit = "commit -q --allow-empty -m m";
    let merge = "merge -q --no-ff -m m s";
    let stays = "Not committing merge; use 'git commit' to complete the merge.\n";
    let kill = "kill -TERM $$";
    let picked = "error: 'prepare-commit-msg' hook failed\n";
    let died = |hook: &str| format!("error: .git/hooks/{hook} died of signal 15\n");
    // The last row as git 2.56.1; 2.43.0 ends with 128 and `fatal: cherry-pick failed`.
    #[rustfmt::skip]
    let rows = [
        ("pre-commit", "exit 3", commit, 1, String::new()),
        ("prepare-commit-msg", "exit 3", commit, 1, String::new()),
        ("commit-msg", "exit 3", commit, 1, String::new()),
        ("post-commit", "exit 3", commit, 0, String::new()),
        ("pre-commit", kill, commit, 1, died("pre-commit")),
        ("post-commit", kill, commit, 0, died("post-commit")),
        ("post-checkout", "exit 3", "checkout -q -b y", 1, String::new()),
        ("post-checkout", "exit 3", "checkout -q -- a", 3, String::new()),
        ("commit-msg", "exit 3", merge, 1, stays.to_string()),
        ("prepare-commit-msg", "exit 3", "cherry-pick --allow-empty s", 1, picked.to_string()),
    ];
    for (hook, body, line, code, said) in rows {
        place.hook(hook, body);
        let out = place.command("r", &[], line);
        let seen = (out.status.code(), err(&out));
        assert_eq!(seen, (Some(code), said), "{hook} {body} {line}");
        place.no_hook(hook);
        if line == merge {
            assert!(place.top.join("r/.git/MERGE_HEAD").is_file());
            place.ok("r", "merge --abort");
        }
    }
    // Without a first line it is a script of the shell; with a wrong one it cannot run.
    let file = place.top.join("r/.git/hooks/pre-commit");
    let cannot =
        "fatal: cannot exec '.git/hooks/pre-commit': No such file or directory\n".to_string();
    for (text, code, said) in [
        ("exit 1\n", 1, String::new()),
        ("exit 0\n", 0, String::new()),
        ("#!/no/such\n", 1, cannot),
    ] {
        place.hook("pre-commit", "");
        fs::write(&file, text).unwrap();
        let out = place.command("r", &[], commit);
        assert_eq!((out.status.code(), err(&out)), (Some(code), said), "{text}");
    }
}

#[test]
fn an_empty_name_is_no_repository_and_no_work_tree() {
    let place = Place::new();
    let no_dir = "fatal: not a git repository: ''\n";
    let no_tree = "fatal: The empty string is not a valid path\n";
    let none = "fatal: not a git repository (or any of the parent directories): .git\n";
    let (dir, tree) = (("GIT_DIR", ""), ("GIT_WORK_TREE", ""));
    #[rustfmt::skip]
    let rows: Vec<(&str, Vars, &str, i32, &str)> = vec![
        ("r", vec![dir], "rev-parse --git-dir", 128, no_dir),
        ("r", vec![dir], "status -s", 128, no_dir),
        ("r", vec![dir, tree], "status -s", 128, no_dir),
        ("r", vec![], "--git-dir= status -s", 128, no_dir),
        ("r", vec![tree], "rev-parse --show-toplevel", 128, no_tree),
        ("r", vec![tree], "log -1", 128, no_tree),
        ("r", vec![tree], "diff", 128, no_tree),
        ("r/.git", vec![tree], "rev-parse HEAD", 128, no_tree),
        ("r", vec![("GIT_DIR", ".git"), tree], "status -s", 128, no_tree),
        ("r", vec![], "--work-tree= status -s", 128, no_tree),
        (".", vec![tree], "status", 128, none),
        ("r", vec![dir], "config core.bare", 1, ""),
        ("r", vec![dir], "hash-object a", 0, ""),
        ("r", vec![dir], "check-ref-format refs/heads/x", 0, ""),
        ("r", vec![dir], "shortlog", 0, ""),
        ("r", vec![dir, tree], "shortlog -s", 0, ""),
        ("r", vec![dir], "log -1", 128, no_dir),
        ("r", vec![tree], "version", 0, ""),
    ];
    for (cwd, envs, line, code, said) in rows {
        let out = place.command(cwd, &envs, line);
        let seen = (out.status.code(), err(&out));
        let what = format!("{cwd} {envs:?} {line}");
        assert_eq!(seen, (Some(code), said.to_string()), "{what}");
    }
}
