//! `init` makes the repository where `--git-dir`, `GIT_DIR` and `--bare` say, and of the kind
//! they ask for.
//!
//! Cite: <https://git-scm.com/docs/git-init>, <https://git-scm.com/docs/git>. Every row was
//! measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

/// The exit code and the error output of `arks` as `git` in `dir`, with `environment` and
/// without the configuration of the machine.
fn arks(dir: &Path, environment: &[(&str, &str)], args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    let out = command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .envs(environment.iter().copied())
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8(out.stderr).unwrap())
}

/// Every repository below `dir`: its path, whether it is bare, and `core.worktree` below `dir`.
fn repositories(top: &Path, dir: &Path, found: &mut Vec<String>) {
    if dir.join("HEAD").is_file() {
        let config = fs::read_to_string(dir.join("config")).unwrap();
        let value = |key: &str| {
            let line = config.lines().find_map(|l| l.trim().strip_prefix(key));
            line.map(|l| l.trim_start_matches([' ', '=']).to_string())
        };
        let kind = match value("bare").as_deref() {
            Some("true") => "bare",
            _ => "not bare",
        };
        let place = dir.strip_prefix(top).unwrap().display().to_string();
        let tree = value("worktree").map_or(String::new(), |tree| {
            let tree = Path::new(&tree).file_name().unwrap().to_owned();
            format!(" worktree {}", tree.to_string_lossy())
        });
        found.push(format!("{place}: {kind}{tree}").replace('\\', "/"));
    }
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            repositories(top, &path, found);
        }
    }
}

/// In a directory with the empty directory `k`.
fn made(environment: &[(&str, &str)], args: &[&str]) -> (Option<i32>, String, String) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("k")).unwrap();
    let (code, text) = arks(dir.path(), environment, args);
    let mut found = Vec::new();
    repositories(dir.path(), dir.path(), &mut found);
    found.sort();
    (code, found.join("; "), text)
}

#[test]
fn options_before_the_command() {
    for (line, code, expected) in [
        ("init", 0, ".git: not bare"),
        ("init --bare", 0, ": bare"),
        ("--bare init", 0, ": bare"),
        ("--bare init sub", 0, "sub: bare"),
        ("--bare -C k init", 0, ": bare"),
        ("-C k --bare init", 0, "k: bare"),
        ("--git-dir=o init", 0, "o: bare"),
        ("--git-dir=o --bare init", 0, "o: bare"),
        ("--git-dir=o init --bare", 0, "o: bare"),
        ("--git-dir=o init sub", 0, "sub/o: bare"),
        ("--git-dir=o init --bare sub", 0, "sub: bare"),
        ("--git-dir=. init", 0, ": bare"),
        ("--git-dir=.git init", 0, ".git: not bare"),
        ("--git-dir=k/.git init", 0, "k/.git: not bare"),
        ("--git-dir=.git --bare init", 0, ".git: bare"),
        ("--git-dir=k/x.git init", 0, "k/x.git: bare"),
        (
            "--git-dir=o --work-tree=k init",
            0,
            "o: not bare worktree k",
        ),
        ("--git-dir=.git --work-tree=. init", 0, ".git: not bare"),
        (
            "--git-dir=.git --work-tree=k init",
            0,
            ".git: not bare worktree k",
        ),
        ("--git-dir=o/p init", 128, ""),
        ("--git-dir=o/ init", 128, ""),
        ("--git-dir=o/.git init", 128, ""),
        ("--git-dir= init", 128, ""),
        ("--work-tree=k init", 128, ""),
        ("--work-tree=k --git-dir=o init --bare", 128, ""),
        ("--git-dir=o init --separate-git-dir=s", 128, ""),
        ("--bare init --separate-git-dir=s", 128, ""),
    ] {
        let args: Vec<&str> = line.split(' ').collect();
        let (is, found, text) = made(&[], &args);
        assert_eq!(
            (is, found.as_str()),
            (Some(code), expected),
            "{line}: {text}"
        );
    }
}

#[test]
fn the_environment() {
    let dir = [("GIT_DIR", "o")];
    let both = [("GIT_DIR", "o"), ("GIT_WORK_TREE", "k")];
    for (environment, line, code, expected) in [
        (&dir[..], "init", 0, "o: bare"),
        (&dir[..], "init --bare", 0, "o: bare"),
        (&dir[..], "--git-dir=x init", 0, "x: bare"),
        (&both[..], "init", 0, "o: not bare worktree k"),
        (&both[..], "--bare init", 128, ""),
        (&both[1..], "init", 128, ""),
        (&[("GIT_DIR", "")][..], "init", 128, ""),
    ] {
        let args: Vec<&str> = line.split(' ').collect();
        let (is, found, text) = made(environment, &args);
        let row = format!("{environment:?} {line}: {text}");
        assert_eq!((is, found.as_str()), (Some(code), expected), "{row}");
    }
}

/// Elsewhere than on Windows `\` is a character of a name.
#[test]
#[cfg_attr(windows, ignore = "a separator there")]
fn a_backslash_in_a_name() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    fs::create_dir(dir.join(r"a\b")).unwrap();
    let args = [r"--git-dir=o\", r"--work-tree=a\b", "init", "-q", "-b", "m"];
    assert_eq!(arks(dir, &[], &args), (Some(0), String::new()));
    let config = fs::read_to_string(dir.join(r"o\/config")).unwrap();
    assert!(config.contains(r"/a\\b"), "{config}");
    let args = [r"--git-dir=o\", "status", "--porcelain"];
    assert_eq!(arks(dir, &[], &args), (Some(0), String::new()));
}

#[test]
fn a_repository_that_is_there_keeps_what_it_has() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let config = || fs::read_to_string(dir.join("o/config")).unwrap();
    assert_eq!(arks(dir, &[], &["init", "-q", "--bare", "o"]).0, Some(0));
    fs::write(dir.join("o/config"), config() + "[a]\n\tb = c\n").unwrap();
    fs::write(dir.join("o/HEAD"), "ref: refs/heads/kept\n").unwrap();
    let before = config();
    assert_eq!(arks(dir, &[], &["--git-dir=o", "init", "-q"]).0, Some(0));
    assert_eq!(config(), before);
    let args = ["--git-dir=o", "--work-tree=.", "init", "-q"];
    assert_eq!(arks(dir, &[], &args).0, Some(0));
    assert!(config().contains("bare = false") && config().contains("b = c"));
    let head = fs::read_to_string(dir.join("o/HEAD")).unwrap();
    assert_eq!(head, "ref: refs/heads/kept\n");
    assert!(!dir.join(".git").exists());

    fs::write(dir.join("link"), "gitdir: o\n").unwrap();
    assert_eq!(arks(dir, &[], &["--git-dir=link", "init"]).0, Some(0));
    fs::write(dir.join("broken"), "gitdir: nowhere\n").unwrap();
    assert_eq!(arks(dir, &[], &["--git-dir=broken", "init"]).0, Some(128));
}

#[test]
fn a_configuration_that_cannot_be_read_stays_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let config = dir.join("r/.git/config");
    for (key, value, is, expected) in [
        ("bare", "maybe", 128, "bad boolean config value 'maybe'"),
        ("repositoryformatversion", "9", 128, "found 9"),
        ("bare", "", 0, "bare = false"),
        ("bare", "yes", 0, "bare = false"),
    ] {
        fs::create_dir_all(dir.join("r")).unwrap();
        assert_eq!(arks(dir, &[], &["init", "-q", "r"]).0, Some(0));
        let made = fs::read_to_string(&config).unwrap();
        let old = made.lines().find(|line| line.trim().starts_with(key));
        let changed = made.replace(old.unwrap(), &format!("\t{key} = {value}"));
        fs::write(&config, &changed).unwrap();
        let (code, text) = arks(dir, &[], &["init", "-q", "r"]);
        let now = fs::read_to_string(&config).unwrap();
        let row = format!("{key} = {value}: {text}\n{now}");
        assert_eq!(code, Some(is), "{row}");
        assert!(row.contains(expected), "{row}");
        assert_eq!(now == changed, is == 128, "{row}");
        fs::remove_dir_all(dir.join("r")).unwrap();
    }
}
