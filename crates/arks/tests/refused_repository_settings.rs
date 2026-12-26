//! Settings of a repository that git refuses: the command ends before it does anything.
//! Cite: <https://git-scm.com/docs/git-config> (`core.bare`, `core.repositoryFormatVersion`,
//! `extensions.worktreeConfig`).

use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The exit code and the first line on standard error.
fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.with_file_name("global"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    let first = text.lines().next().unwrap_or_default();
    (out.status.code(), first.to_string())
}

/// Every file below `dir` with its bytes.
fn files(dir: &Path, found: &mut Vec<(String, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => files(&path, found),
            false => found.push((path.display().to_string(), std::fs::read(&path).unwrap())),
        }
    }
    found.sort();
}

#[test]
fn nothing_is_done_with_a_value_that_git_refuses() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(root.join("global"), "[some]\n\tkey = value\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["init", "-q", "--bare", "../to.git"],
        // Without the upkeep that git 2.56 does behind a commit that has ended.
        &[
            "-c",
            "maintenance.auto=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "one",
        ],
    ] {
        assert_eq!(run("git", &repo, args).0, Some(0), "git {args:?}");
    }
    let config = repo.join(".git/config");
    let kept = std::fs::read_to_string(&config).unwrap();
    for (section, key, value) in [
        ("core", "bare", "maybe"),
        ("core", "repositoryformatversion", "x"),
        ("extensions", "worktreeConfig", "maybe"),
    ] {
        let others = kept.lines().filter(|line| !line.contains(key));
        let mut text: String = others.map(|line| format!("{line}\n")).collect();
        text += &format!("[{section}]\n\t{key} = {value}\n");
        std::fs::write(&config, text).unwrap();
        let mut before = Vec::new();
        files(root, &mut before);
        for args in [
            &["status"][..],
            &["commit", "--allow-empty", "-m", "two"],
            &["log", "-1"],
            &["push", "../to.git", "main"],
            &["config", "--list"],
            &["config", "--local", "--list"],
            &["config", "--global", "some.key"],
            &["config", "--global", "some.key", "other"],
            &["config", "--file", "../other", "some.key", "other"],
            &["config", "some.key", "other"],
            &["config", "--unset", "core.bare"],
        ] {
            let [arks, git] = [ARKS, "git"].map(|program| run(program, &repo, args));
            // The end of the line can name the file, which git does relative to `repo`.
            let said = |(code, line): (Option<i32>, String)| {
                (code, line.split(" in file ").next().unwrap().to_string())
            };
            let (arks, git) = (said(arks), said(git));
            assert_eq!(arks, git, "{key} = {value}, {args:?}");
            assert_eq!(arks.0, Some(128), "{key} = {value}, {args:?}");
            let mut after = Vec::new();
            files(root, &mut after);
            let gone = before.iter().filter(|file| !after.contains(file));
            let new = after.iter().filter(|file| !before.contains(file));
            let names: Vec<_> = gone.chain(new).map(|(name, _)| name).collect();
            assert!(names.is_empty(), "{key} = {value}, {args:?}: {names:?}");
        }
    }
}
