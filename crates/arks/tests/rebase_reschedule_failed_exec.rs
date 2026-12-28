//! `rebase --reschedule-failed-exec` and `rebase.rescheduleFailedExec` put a failed `exec` step
//! back on the list, so that `--continue` runs it again (#1984). Compared with git, also when the
//! other program goes on.
//! Cite: <https://git-scm.com/docs/git-rebase#Documentation/git-rebase.txt---reschedule-failed-exec>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Option<i32> {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "C")
        .env("GIT_COMMITTER_EMAIL", "c@example.com")
        .env("GIT_COMMITTER_DATE", "1700000500 +0000")
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .output()
        .unwrap();
    out.status.code()
}

/// `topic` has two commits that `main` lacks. `None` without git.
fn repository(setting: Option<&str>) -> Option<TempDir> {
    Command::new("git").arg("--version").output().ok()?;
    let outer = TempDir::new().unwrap();
    let dir = outer.path();
    let git = |args: &[&str]| assert_eq!(run("git", dir, args), Some(0), "{args:?}");
    let commit = |name: &str| {
        fs::write(dir.join(name), name).unwrap();
        git(&["add", name]);
        git(&["commit", "-qm", name]);
    };
    git(&["init", "-q", "-b", "main"]);
    if let Some(value) = setting {
        git(&["config", "rebase.rescheduleFailedExec", value]);
    }
    commit("base");
    git(&["checkout", "-q", "-b", "topic"]);
    commit("one");
    commit("two");
    git(&["checkout", "-q", "main"]);
    commit("main");
    git(&["checkout", "-q", "topic"]);
    Some(outer)
}

/// The first word of each step that is left, or `None` when the rebase is over.
fn left(dir: &Path) -> Option<Vec<String>> {
    let list = fs::read_to_string(dir.join(".git/rebase-merge/git-rebase-todo")).ok()?;
    let steps = list.lines().filter(|line| !line.starts_with('#'));
    let words = steps.filter_map(|line| line.split(' ').next().filter(|word| !word.is_empty()));
    Some(words.map(str::to_owned).collect())
}

#[test]
fn a_failed_step_is_run_again() {
    let on = "--reschedule-failed-exec";
    let off = "--no-reschedule-failed-exec";
    for (setting, option, is_again) in [
        (None, None, false),
        (None, Some(on), true),
        (Some("true"), None, true),
        (Some("true"), Some(off), false),
        (Some("false"), Some(on), true),
    ] {
        for [begins, next] in [["git", "git"], [ARKS, ARKS], ["git", ARKS], [ARKS, "git"]] {
            let what = format!("{setting:?} {option:?} {begins} {next}");
            let Some(outer) = repository(setting) else {
                return;
            };
            let dir = outer.path();
            // The command fails until the file is there.
            let mut args = vec!["rebase", "-x", "echo x >>.git/runs; test -e .git/good"];
            args.extend(option);
            args.push("main");
            assert_eq!(run(begins, dir, &args), Some(1), "{what}");
            let steps: &[&str] = if is_again {
                &["exec", "pick", "exec"]
            } else {
                &["pick", "exec"]
            };
            assert_eq!(left(dir).unwrap(), steps, "{what}");

            if is_again {
                assert_eq!(run(next, dir, &["rebase", "--continue"]), Some(1), "{what}");
                assert_eq!(left(dir).unwrap(), steps, "{what}");
            }
            fs::write(dir.join(".git/good"), "").unwrap();
            assert_eq!(run(next, dir, &["rebase", "--continue"]), Some(0), "{what}");
            assert_eq!(left(dir), None, "{what}");
            let runs = fs::read_to_string(dir.join(".git/runs")).unwrap();
            assert_eq!(runs.lines().count(), if is_again { 4 } else { 2 }, "{what}");
        }
    }
}

/// The apply backend runs no commands.
#[test]
fn the_apply_backend_refuses_the_option() {
    let Some(outer) = repository(Some("true")) else {
        return;
    };
    let rebase = |option| run(ARKS, outer.path(), &["rebase", "--apply", option, "main"]);
    assert_eq!(rebase("--reschedule-failed-exec"), Some(128));
    assert_eq!(rebase("--no-reschedule-failed-exec"), Some(0));
}
