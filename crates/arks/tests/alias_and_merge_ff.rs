//! End-to-end CLI tests for `alias.*` expansion and `merge.ff` (#1017).
//!
//! Git behaviour: git-config(1) `alias.*` (a command wins over an alias, the
//! value is split like a command line, `!` runs a shell command from the top
//! of the work tree) and `merge.ff`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Alias Tester")
        .env("GIT_AUTHOR_EMAIL", "alias@example.com")
        .env("GIT_COMMITTER_NAME", "Alias Tester")
        .env("GIT_COMMITTER_EMAIL", "alias@example.com")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-b", "main"]);
    fs::write(root.join("a"), "1\n").unwrap();
    fs::write(root.join("d/t.txt"), "hello\n").unwrap();
    out(&root, &["add", "a", "d/t.txt"]);
    out(&root, &["commit", "-m", "init"]);
    (dir, root)
}

fn subject(root: &Path) -> String {
    out(root, &["log", "-1", "--format=%s"]).trim().to_string()
}

fn parents(root: &Path) -> usize {
    out(root, &["log", "-1", "--format=%p"])
        .split_whitespace()
        .count()
}

#[test]
fn an_alias_expands_to_its_command_line() {
    let (_dir, root) = repo();
    out(&root, &["config", "alias.ci", "commit -qam"]);
    out(&root, &["config", "alias.lg", "log --format='%s | %an' -1"]);

    fs::write(root.join("a"), "2\n").unwrap();
    out(&root, &["ci", "aliased"]);
    assert_eq!(subject(&root), "aliased");
    // Quoted words stay one argument; arguments follow the expansion.
    assert_eq!(out(&root, &["lg"]).trim(), "aliased | Alias Tester");
    // Global options inside the alias value are honoured.
    assert_eq!(
        out(
            &root,
            &[
                "-c",
                "alias.cfg=-c core.abbrev=40 log -1 --format=%s",
                "cfg"
            ]
        )
        .trim(),
        "aliased"
    );
    // `-c alias.<name>=...` works for one invocation.
    assert_eq!(
        out(
            &root,
            &["-c", "alias.x=rev-parse --abbrev-ref", "x", "HEAD"]
        )
        .trim(),
        "main"
    );
}

#[test]
fn a_command_wins_over_an_alias_and_loops_are_refused() {
    let (_dir, root) = repo();
    out(&root, &["config", "alias.status", "log -1"]);
    fs::write(root.join("a"), "2\n").unwrap();
    assert_eq!(out(&root, &["status", "-s"]).trim(), "M a");

    out(&root, &["config", "alias.l1", "l2"]);
    out(&root, &["config", "alias.l2", "l1"]);
    let looped = arks(&root, &["l1"]);
    assert_eq!(looped.status.code(), Some(128));
    assert!(
        err(&looped).contains(
            "fatal: alias loop detected: expansion of 'l1' does not terminate:\n  l1 <==\n  l2 ==>"
        ),
        "{}",
        err(&looped)
    );

    // A name that is neither a command nor an alias still fails.
    assert!(!arks(&root, &["no-such-command"]).status.success());
}

#[test]
fn a_shell_alias_runs_from_the_top_with_arguments_and_exit_code() {
    let (_dir, root) = repo();
    out(&root, &["config", "alias.hi", "!echo hi"]);
    assert_eq!(out(&root, &["hi", "there"]).trim(), "hi there");

    out(
        &root,
        &[
            "config",
            "alias.top",
            "!ls a; echo \"prefix=[$GIT_PREFIX]\"; exit 3",
        ],
    );
    let top = arks(&root.join("d"), &["top"]);
    assert_eq!(top.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&top.stdout).into_owned();
    // `a` exists only at the top of the work tree.
    assert!(stdout.lines().any(|l| l.trim() == "a"), "{stdout}");
    assert!(stdout.contains("prefix=[d/]"), "{stdout}");
}

#[test]
fn merge_ff_config_sets_the_default_fast_forward_mode() {
    let (_dir, root) = repo();
    out(&root, &["switch", "-q", "-c", "side"]);
    fs::write(root.join("y"), "y\n").unwrap();
    out(&root, &["add", "y"]);
    out(&root, &["commit", "-qm", "y"]);
    out(&root, &["switch", "-q", "main"]);
    let base = out(&root, &["rev-parse", "HEAD"]).trim().to_string();

    // merge.ff=false: a merge commit where a fast-forward was possible.
    out(&root, &["config", "merge.ff", "false"]);
    out(&root, &["merge", "-q", "side", "-m", "mm"]);
    assert_eq!(parents(&root), 2);

    // The command line overrides the configuration.
    out(&root, &["reset", "-q", "--hard", &base]);
    out(&root, &["merge", "-q", "--ff", "side"]);
    assert_eq!(parents(&root), 1);

    // merge.ff=only refuses a merge that cannot fast-forward.
    out(&root, &["reset", "-q", "--hard", &base]);
    fs::write(root.join("z"), "z\n").unwrap();
    out(&root, &["add", "z"]);
    out(&root, &["commit", "-qm", "z"]);
    out(&root, &["config", "merge.ff", "only"]);
    let refused = arks(&root, &["merge", "-q", "side"]);
    assert_eq!(refused.status.code(), Some(128), "{}", err(&refused));
    assert_eq!(subject(&root), "z");
    // `--no-ff` on the command line still merges.
    out(&root, &["merge", "-q", "--no-ff", "side", "-m", "mm"]);
    assert_eq!(parents(&root), 2);
}

#[test]
fn help_names_what_an_alias_stands_for() {
    let (_dir, root) = repo();
    out(&root, &["config", "alias.l", "log -1 --format=%s"]);
    out(&root, &["config", "alias.l2", "l"]);
    out(&root, &["config", "alias.h", "!echo hi"]);
    out(&root, &["config", "alias.log", "status"]);
    let said = |value: &str| format!("'l' is aliased to '{value}'\n");

    // `help <alias>` says so on the standard output, and that is all.
    assert_eq!(out(&root, &["help", "l"]), said("log -1 --format=%s"));
    assert_eq!(out(&root, &["help", "h"]), "'h' is aliased to '!echo hi'\n");
    // A command wins over an alias of the same name.
    assert!(!out(&root, &["help", "log"]).contains("aliased"));

    // `--help` right after the alias: the same on the standard error, then the help.
    let shown = arks(&root, &["l", "--help"]);
    assert!(shown.status.success(), "{}", err(&shown));
    assert!(err(&shown).starts_with(&said("log -1 --format=%s")));
    assert!(String::from_utf8_lossy(&shown.stdout).contains("log"));
    // Only one step is taken, and there is no page on an alias.
    let second = arks(&root, &["l2", "--help"]);
    assert_eq!(second.status.code(), Some(16), "{}", err(&second));
    assert!(err(&second).contains("'l2' is aliased to 'l'\n"));

    // A shell alias does not run for `--help`, and runs for `-h`.
    let shell = arks(&root, &["h", "--help"]);
    assert_eq!(
        String::from_utf8_lossy(&shell.stdout),
        "'h' is aliased to '!echo hi'\n"
    );
    let shell = arks(&root, &["h", "-h"]);
    assert_eq!(String::from_utf8_lossy(&shell.stdout), "hi -h\n");
    assert!(err(&shell).contains("'h' is aliased to '!echo hi'\n"));
}
