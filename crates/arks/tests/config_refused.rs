//! A configuration that git refuses ends the command before it does anything: with 128 and
//! git's words. Every row runs with stock Git too, on a copy of its own.
//! Cite: <https://git-scm.com/docs/git-config#_configuration_file>,
//! <https://git-scm.com/docs/git-config#_includes>,
//! <https://git-scm.com/docs/git-config#ENVIRONMENT>.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Runs `program` in `root/dir`: exit code, standard output and standard error, with `root`
/// written as `ROOT`. The directory for temporary files can be reached through a link, and
/// git names some files by the resolved path.
fn run(
    program: &str,
    root: &Path,
    dir: &str,
    env: &[&str],
    args: &[&str],
) -> (i32, String, String) {
    let root = &root.canonicalize().unwrap();
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    command
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("global"))
        .env("HOME", root)
        .env("LC_ALL", "C");
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "t");
        command.env(format!("GIT_{who}_EMAIL"), "t@example.com");
        // Both copies get the same commit, whatever the second in which they are made.
        command.env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    let place = |text: &str| text.replace("ROOT", &root.to_string_lossy());
    for pair in env {
        let (name, value) = pair.split_once('=').unwrap();
        command.env(name, place(value));
    }
    let out = command
        .args(args.iter().map(|arg| place(arg)))
        .current_dir(root.join(dir))
        .output()
        .unwrap();
    let text =
        |bytes: &[u8]| String::from_utf8_lossy(bytes).replace(&*root.to_string_lossy(), "ROOT");
    let code = out.status.code().unwrap_or(-1);
    (code, text(&out.stdout), text(&out.stderr))
}

/// Takes the lines out that git writes on some systems only, so that the rows can name the
/// line after the `count` others.
fn without_lines_of_the_system(config: &Path, count: usize) {
    let text = std::fs::read_to_string(config).unwrap();
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.contains("ignorecase") && !line.contains("precomposeunicode"))
        .collect();
    assert_eq!(lines.len(), count, "{}: {text}", config.display());
    std::fs::write(config, lines.join("\n") + "\n").unwrap();
}

/// A repository `r` with one commit and a changed file, a linked work tree `l`, a bare one
/// `b.git`, and `none`, which is in no repository; `to-r` and `to-l` are links. Then `files`
/// are appended to; a text of `<directory>` makes a directory instead.
fn setup(files: &[(&str, &str)]) -> TempDir {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    for dir in ["none", "r/sub"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(root.join("global"), "").unwrap();
    std::fs::write(root.join("r/a"), "one\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "a"],
        &["-c", "maintenance.auto=false", "commit", "-q", "-m", "one"],
        &["worktree", "add", "-q", "../l"],
        &["clone", "-q", "--bare", ".", "../b.git"],
    ] {
        assert_eq!(run("git", root, "r", &[], args).0, 0, "git {args:?}");
    }
    without_lines_of_the_system(&root.join("r/.git/config"), 5);
    without_lines_of_the_system(&root.join("b.git/config"), 6);
    for name in ["r", "l"] {
        std::os::unix::fs::symlink(name, root.join(format!("to-{name}"))).unwrap();
    }
    std::fs::write(root.join("r/a"), "two\n").unwrap();
    for (name, text) in files {
        let path = root.join(name);
        if *text == "<directory>" {
            let _ = std::fs::remove_file(&path);
            std::fs::create_dir(&path).unwrap();
            continue;
        }
        let mut whole = std::fs::read_to_string(&path).unwrap_or_default();
        whole.push_str(text);
        std::fs::write(&path, whole).unwrap();
    }
    temp
}

/// Every file below `dir`, with its bytes.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                found.insert(path.to_string_lossy().into_owned(), bytes);
            }
        }
    }
    found
}

/// git repeats one warning for a directory, a different number of times for each command.
fn once(stderr: &str) -> String {
    let mut lines: Vec<&str> = stderr.lines().collect();
    lines.dedup();
    lines.join("\n")
}

struct Row<'a> {
    files: &'a [(&'a str, &'a str)],
    dir: &'a str,
    env: &'a [&'a str],
    args: &'a [&'a str],
    /// The last line of standard error.
    last: &'a str,
}

fn refused(rows: &[Row<'_>]) {
    for Row {
        files: changed,
        dir,
        env,
        args,
        last,
    } in rows
    {
        let what = format!("{changed:?} in {dir}, {env:?} {args:?}");
        let (temp, stock) = (setup(changed), setup(changed));
        let before = files(temp.path());
        let ours = run(ARKS, temp.path(), dir, env, args);
        let theirs = run("git", stock.path(), dir, env, args);
        assert_eq!(theirs.0, 128, "git, {what}");
        assert_eq!(theirs.2.lines().last(), Some(*last), "git, {what}");
        assert_eq!((ours.0, &ours.1), (theirs.0, &theirs.1), "{what}");
        assert_eq!(once(&ours.2), once(&theirs.2), "{what}");
        assert!(
            before == files(temp.path()),
            "something was written: {what}"
        );
    }
}

/// Files, directory, environment and arguments.
type Good<'a> = (
    &'a [(&'a str, &'a str)],
    &'a str,
    &'a [&'a str],
    &'a [&'a str],
);

fn goes_on(rows: &[Good<'_>]) {
    for (changed, dir, env, args) in rows {
        let what = format!("{changed:?} in {dir}, {env:?} {args:?}");
        let (temp, stock) = (setup(changed), setup(changed));
        let ours = run(ARKS, temp.path(), dir, env, args);
        let theirs = run("git", stock.path(), dir, env, args);
        assert_eq!(theirs.0, 0, "git, {what}: {}", theirs.2);
        assert_eq!(ours.0, 0, "{what}: {}", ours.2);
        if !args.contains(&"--version") {
            assert_eq!(ours.1, theirs.1, "{what}");
        }
    }
}

const OWN: &[(&str, &str)] = &[("r/.git/config", "%\n")];
const GLOBAL: &[(&str, &str)] = &[("global", "%\n")];

#[test]
fn every_command_stops_at_a_line_that_cannot_be_read() {
    let line = "fatal: bad config line 6 in file .git/config";
    let global = "fatal: bad config line 1 in file ROOT/global";
    let row = |files, dir, args, last| Row {
        files,
        dir,
        env: &[],
        args,
        last,
    };
    refused(&[
        row(OWN, "r", &["status"], line),
        row(OWN, "r", &["add", "a"], line),
        row(OWN, "r", &["commit", "-q", "-a", "-m", "two"], line),
        row(OWN, "r", &["checkout", "-f"], line),
        row(OWN, "r", &["reset", "--hard"], line),
        row(OWN, "r", &["stash"], line),
        row(OWN, "r", &["tag", "t"], line),
        row(OWN, "r", &["gc", "-q"], line),
        row(OWN, "r", &["config", "a.b"], line),
        row(OWN, "r", &["config", "a.b", "c"], line),
        row(OWN, "r", &["config", "--global", "a.b", "c"], line),
        row(OWN, "r", &["diff", "--no-index", "a", "a"], line),
        row(OWN, "r", &["no-such-command"], line),
        row(GLOBAL, "r", &["status"], global),
        row(GLOBAL, "none", &["init", "-q", "n"], global),
        row(GLOBAL, "none", &["clone", "-q", "../r", "n"], global),
        row(GLOBAL, "none", &["config", "a.b"], global),
        row(GLOBAL, "none", &["--version"], global),
        row(GLOBAL, "none", &["check-ref-format", "a/b"], global),
    ]);
}

#[test]
fn commands_for_another_repository_go_on() {
    goes_on(&[
        (OWN, "r", &[], &["--version"]),
        (OWN, "r", &[], &["check-ref-format", "a/b"]),
        (OWN, "r", &[], &["stripspace"]),
        (OWN, "r", &[], &["init", "-q", "../n"]),
        (OWN, "r", &[], &["init", "-q", "-b", "x", "../n"]),
        (OWN, "r", &[], &["init", "-q", "../l/again"]),
        (OWN, "r", &[], &["clone", "-q", "../b.git", "../n"]),
        (OWN, "none", &[], &["config", "--list"]),
        (
            OWN,
            "none",
            &["GIT_CONFIG_GLOBAL=ROOT/no"],
            &["config", "--list"],
        ),
        (OWN, "b.git", &[], &["rev-parse", "HEAD"]),
        (&[], "none", &[], &["-c", "nokey", "--version"]),
        (&[], "none", &[], &["-c", "nokey", "stripspace"]),
    ]);
}

#[test]
fn files_are_named_as_git_names_them() {
    let bare: &[(&str, &str)] = &[("b.git/config", "%\n")];
    let row = |files, dir, env, args, last| Row {
        files,
        dir,
        env,
        args,
        last,
    };
    let linked = &[
        ("r/.git/config", "[extensions]\n\tworktreeConfig = true\n"),
        ("r/.git/worktrees/l/config.worktree", "%\n"),
    ];
    refused(&[
        row(
            OWN,
            "r/sub",
            &[],
            &["status"],
            "fatal: bad config line 6 in file .git/config",
        ),
        row(
            OWN,
            "none",
            &[],
            &["-C", "../r", "status"],
            "fatal: bad config line 6 in file .git/config",
        ),
        row(
            OWN,
            "l",
            &[],
            &["status"],
            "fatal: bad config line 6 in file ROOT/r/.git/config",
        ),
        row(
            OWN,
            "r/.git",
            &[],
            &["rev-parse", "HEAD"],
            "fatal: bad config line 6 in file ./config",
        ),
        row(
            OWN,
            "none",
            &["GIT_DIR=../r/.git"],
            &["rev-parse", "HEAD"],
            "fatal: bad config line 6 in file ../r/.git/config",
        ),
        row(
            OWN,
            "none",
            &[],
            &["--git-dir=ROOT/r/.git", "log"],
            "fatal: bad config line 6 in file ROOT/r/.git/config",
        ),
        row(
            OWN,
            "none",
            &[],
            &["-C", "../to-r/sub", "status"],
            "fatal: bad config line 6 in file .git/config",
        ),
        row(
            OWN,
            "none",
            &[],
            &["-C", "ROOT/to-l", "status"],
            "fatal: bad config line 6 in file ROOT/r/.git/config",
        ),
        row(
            OWN,
            "none",
            &[],
            &["--git-dir=ROOT/to-r/.git", "log"],
            "fatal: bad config line 6 in file ROOT/to-r/.git/config",
        ),
        row(
            bare,
            "b.git",
            &[],
            &["rev-parse", "HEAD"],
            "fatal: bad config line 7 in file ./config",
        ),
        row(
            linked,
            "l",
            &[],
            &["status"],
            "fatal: bad config line 1 in file ROOT/r/.git/worktrees/l/config.worktree",
        ),
    ]);
}

#[test]
fn files_that_are_included() {
    let include = |path: &'static str| ("r/.git/config", path);
    let row = |files, last| Row {
        files,
        dir: "r",
        env: &[],
        args: &["add", "a"],
        last,
    };
    refused(&[
        row(
            &[include("[include]\n\tpath = inc\n"), ("r/.git/inc", "%\n")],
            "fatal: bad config line 1 in file .git/inc",
        ),
        row(
            &[include("[include]\n\tpath = ~/inc\n"), ("inc", "%\n")],
            "fatal: bad config line 1 in file ROOT/inc",
        ),
        row(
            &[
                include("[include]\n\tpath = inc\n"),
                ("r/.git/inc", "<directory>"),
            ],
            "fatal: bad config line 7 in file .git/config",
        ),
        row(
            &[include("[include]\n\tpath\n")],
            "fatal: bad config line 7 in file .git/config",
        ),
        row(
            &[include("[include]\n\tpath = config\n")],
            "This might be due to circular includes.",
        ),
        row(
            &[("global", "[include]\n\tpath = inc\n"), ("inc", "%\n")],
            "fatal: bad config line 1 in file ROOT/inc",
        ),
    ]);
    goes_on(&[
        (
            &[include("[include]\n\tpath = none\n")],
            "r",
            &[],
            &["add", "a"],
        ),
        (
            &[
                include("[extensions]\n\tx\n[a]\n"),
                ("r/.git/config.worktree", "%\n"),
            ],
            "r",
            &[],
            &["config", "--global", "--list"],
        ),
    ]);
}

#[test]
fn files_that_cannot_be_opened() {
    let row = |files, dir, args| Row {
        files,
        dir,
        env: &[],
        args,
        last: "fatal: unknown error occurred while reading the configuration files",
    };
    refused(&[
        row(&[("r/.git/config", "<directory>")], "r", &["add", "a"]),
        row(&[("global", "<directory>")], "r", &["add", "a"]),
        row(&[("global", "<directory>")], "none", &["init", "-q", "n"]),
    ]);
}

#[test]
fn the_error_that_git_finds_first() {
    let include = "[include]\n\tpath = inc\n";
    let row = |files, last| Row {
        files,
        dir: "r",
        env: &[],
        args: &["-c", "nokey", "add", "a"],
        last,
    };
    refused(&[
        row(
            &[GLOBAL[0], OWN[0]],
            "fatal: bad config line 1 in file ROOT/global",
        ),
        row(
            &[("global", include), ("inc", "%\n"), OWN[0]],
            "fatal: bad config line 1 in file ROOT/inc",
        ),
        row(
            &[("global", "<directory>"), OWN[0]],
            "fatal: bad config line 6 in file .git/config",
        ),
        row(
            &[("r/.git/config", include), ("r/.git/inc", "%\n"), OWN[0]],
            "fatal: bad config line 8 in file .git/config",
        ),
        row(
            &[("r/.git/config", include), ("r/.git/inc", "%\n")],
            "fatal: bad config line 1 in file .git/inc",
        ),
        row(
            &[("r/.git/config", "[core]\n\tbare = maybe\n"), OWN[0]],
            "fatal: bad boolean config value 'maybe' for 'core.bare'",
        ),
        row(
            &[
                ("r/.git/config", "[extensions]\n\tworktreeConfig\n"),
                ("r/.git/config", include),
                ("r/.git/inc", "%\n"),
                ("r/.git/config.worktree", "%\n"),
            ],
            "fatal: bad config line 1 in file .git/config.worktree",
        ),
    ]);
}

#[test]
fn settings_of_the_environment_and_of_the_command_line() {
    let last = "fatal: unable to parse command-line config";
    let env = |env, dir, args| Row {
        files: &[],
        dir,
        env,
        args,
        last,
    };
    refused(&[
        env(&[], "r", &["-c", "nokey", "add", "a"]),
        env(&[], "none", &["-c", "nokey", "init", "-q", "n"]),
        env(&[], "none", &["-c", "nokey", "write-tree", "-h"]),
        env(&[], "none", &["-c", "nokey", "no-command"]),
        env(&[], "r", &["-c", "a.1=b", "add", "a"]),
        env(&[], "r", &["-c", "=b", "add", "a"]),
        env(&[], "r", &["-c", "a.x\ny.b=c", "add", "a"]),
        env(&[], "r", &["-c", "include.path=inc", "add", "a"]),
        env(&[], "r", &["-c", "include.path", "add", "a"]),
        env(&["GIT_CONFIG_COUNT=x"], "r", &["add", "a"]),
        env(&["GIT_CONFIG_COUNT=-1"], "r", &["add", "a"]),
        env(&["GIT_CONFIG_COUNT=1"], "r", &["add", "a"]),
        env(
            &["GIT_CONFIG_COUNT=1", "GIT_CONFIG_KEY_0=a.b"],
            "r",
            &["add", "a"],
        ),
        env(&["GIT_CONFIG_PARAMETERS=a.b=c"], "r", &["add", "a"]),
        env(&["GIT_CONFIG_PARAMETERS='a.b'c"], "r", &["add", "a"]),
        Row {
            files: &[("inc", "%\n")],
            dir: "r",
            env: &[],
            args: &["-c", "include.path=ROOT/inc", "add", "a"],
            last: "fatal: bad config line 1 in file ROOT/inc",
        },
        Row {
            files: &[],
            dir: "r",
            env: &["GIT_CONFIG_NOSYSTEM=x"],
            args: &["add", "a"],
            last: "fatal: bad boolean environment value 'x' for 'GIT_CONFIG_NOSYSTEM'",
        },
        Row {
            files: &[],
            dir: "none",
            env: &[],
            args: &["-c", "nokey", "status"],
            last: "fatal: not a git repository (or any of the parent directories): .git",
        },
        Row {
            files: &[],
            dir: "none",
            env: &[],
            args: &["-c", "nokey", "write-tree"],
            last: "fatal: not a git repository (or any of the parent directories): .git",
        },
    ]);
}
