//! Stock git does no maintenance in the background of the tests that this can disturb.
//!
//! git 2.56.1 goes on with `git maintenance run --auto --detach` after `commit` and others have
//! ended. It meets the next step of a test: `.git/objects/maintenance.lock` vanishes while a
//! repository is copied, and a half-made `.git/worktrees/<name>` is taken away.
//! Such tests give stock git `tests/stock-git.config` as its global configuration.

use std::path::{Path, PathBuf};
use std::process::Command;

const CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");

/// git ignores a global file that is missing, without a word: only this test notices it.
#[test]
fn stock_git_reads_that_maintenance_is_off() {
    assert!(
        Path::new(CONFIG).is_file(),
        "{CONFIG} is missing: put it back, git ignores a missing file silently"
    );
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("SKIP: no stock git");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.current_dir(dir.path()).args(args);
        command.env("GIT_CONFIG_NOSYSTEM", "1");
        command.env("GIT_CONFIG_GLOBAL", CONFIG);
        command.output().unwrap()
    };
    assert!(git(&["init", "-q"]).status.success());
    let auto = git(&["config", "--type=bool", "maintenance.auto"]);
    assert_eq!(String::from_utf8_lossy(&auto.stdout), "false\n");
}

/// Commands of stock git after which its maintenance goes on in the background.
const STARTS: [&str; 6] = ["commit", "merge", "am", "pull", "fetch", "push"];

/// The rule: a test file is at risk if it starts stock git, uses one of `STARTS`, and copies a
/// directory, uses `worktree add`, writes in `.git/worktrees`, or lists `.git`.
#[test]
fn tests_at_risk_turn_maintenance_off() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for part in ["crates", "verify"] {
        rust_files(&root.join(part), &mut files);
    }
    files.sort();
    let mut faults = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        if let Some(fault) = fault_of(&text) {
            let name = file.strip_prefix(&root).unwrap_or(&file);
            faults.push(format!("{}: {fault}", name.display()));
        }
    }
    assert!(faults.is_empty(), "\n{}\n", faults.join("\n"));
}

fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().unwrap() != "target" {
                rust_files(&path, files);
            }
        } else if path.extension().is_some_and(|e| e == "rs")
            && !path.ends_with("stock_git_maintenance.rs")
        {
            files.push(path);
        }
    }
}

/// What is wrong with a test file, and what to do.
fn fault_of(text: &str) -> Option<String> {
    let code: Vec<&str> = (text.lines())
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect();
    let code = code.join("\n");
    if !code.contains("#[test]") {
        return None;
    }
    if code.contains("stock-git.config") {
        return code.contains("--global").then(|| {
            "uses tests/stock-git.config and `config --global`, which would write into that file. \
             Use a global file of its own and `git config maintenance.auto false` after `git init`"
                .to_string()
        });
    }
    let off = ["maintenance.auto", "[maintenance]"]
        .iter()
        .any(|word| code.contains(word));
    if off || !starts_stock_git(&code) {
        return None;
    }
    let risk = risk_of(&code)?;
    Some(format!(
        "{risk}, and the maintenance of stock git can meet it. Give git \
         `.env(\"GIT_CONFIG_GLOBAL\", concat!(env!(\"CARGO_MANIFEST_DIR\"), \
         \"/tests/stock-git.config\"))`, or run `git config maintenance.auto false` after `git init`"
    ))
}

/// Stock git is started by its name, or by a helper that takes the program as an argument.
/// `"git"` as the personality of arks and `git --version` do not count.
fn starts_stock_git(code: &str) -> bool {
    let code: String = code.split_whitespace().collect();
    let code = code
        .replace(r#""ARKS_PERSONALITY","git""#, "")
        .replace(r#"Command::new("git").arg("--version")"#, "")
        .replace(r#"Command::new("git").args(["--version"])"#, "");
    let by_argument = code.split("Command::new(").skip(1).any(|rest| {
        let name = rest.split(')').next().unwrap_or_default();
        name == r#""sh""#
            || name
                .chars()
                .all(|c| c.is_ascii_lowercase() || "&_".contains(c))
    });
    let starts = STARTS.iter().any(|command| {
        [
            format!("\"{command}\""),
            format!("\"{command}-"),
            format!("git{command}"),
        ]
        .iter()
        .any(|form| code.contains(form.as_str()))
    });
    starts && (code.contains(r#"Command::new("git")"#) || by_argument && code.contains(r#""git""#))
}

fn risk_of(code: &str) -> Option<&'static str> {
    let bodies = || (code.split("fn ").skip(1)).filter(|body| body.contains("read_dir("));
    let flat: String = code.split_whitespace().collect();
    let writes = ["create_dir", "write(", "rename(", "remove_"];
    let in_worktrees = |s: &str| s.contains("worktrees") && writes.iter().any(|w| s.contains(w));
    if bodies().any(|body| body.contains("copy(")) || code.contains(r#"Command::new("cp")"#) {
        Some("copies a directory")
    } else if flat.contains(r#""worktree","add""#) || code.contains("worktree add") {
        Some("uses `worktree add`")
    } else if flat.split(';').any(in_worktrees) {
        Some("writes in `.git/worktrees`")
    } else if bodies().any(lists_git_dir) {
        Some("lists `.git`")
    } else {
        None
    }
}

/// A function with `read_dir` that names a place in `.git`, or walks into directories and does
/// not leave `.git` out.
fn lists_git_dir(body: &str) -> bool {
    let skips = body.contains(r#"== ".git""#) || body.contains(r#"!= ".git""#);
    !skips
        && [".git", "objects", "is_dir()"]
            .iter()
            .any(|word| body.contains(word))
}
