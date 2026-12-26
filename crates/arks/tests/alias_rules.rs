//! End-to-end CLI tests for the rules of `alias.*` beyond a plain expansion (#1536).
//!
//! Git behaviour: git-config(1) `alias.*` and git(1) OPTIONS; the messages are those of
//! git 2.43.0 and 2.56.1.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_PREFIX"] {
        command.env_remove(name);
    }
    command
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Alias Tester")
        .env("GIT_AUTHOR_EMAIL", "alias@example.com")
        .env("GIT_COMMITTER_NAME", "Alias Tester")
        .env("GIT_COMMITTER_EMAIL", "alias@example.com")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-config"))
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(o.status.success(), "{args:?} failed: {}", err(&o));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Runs the alias `q` with `value`: the exit code and the standard error.
fn run(root: &Path, value: &str, more: &[&str]) -> (Option<i32>, String) {
    let setting = format!("alias.q={value}");
    let mut args = vec!["-c", &setting, "q"];
    args.extend(more);
    let o = arks(root, &args);
    (o.status.code(), err(&o))
}

fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("d/f"), "1\n").unwrap();
    out(&root, &["add", "d/f"]);
    out(&root, &["commit", "-qm", "init"]);
    (dir, root)
}

#[test]
fn an_alias_that_leads_to_no_command_says_so() {
    let (_dir, root) = repo();
    for (value, word) in [
        ("no-such-command", "no-such-command"),
        ("no-such-command a", "no-such-command"),
        ("", ""),
        (" log", ""),
        ("--version", "--version"),
        ("-h", "-h"),
    ] {
        let said = format!("expansion of alias 'q' failed; '{word}' is not a git command\n");
        assert_eq!(run(&root, value, &[]), (Some(1), said), "{value:?}");
    }
    let (code, said) = run(&root, "q -1", &[]);
    assert_eq!(
        (code, said.as_str()),
        (Some(128), "fatal: recursive alias: q\n")
    );
    // The name that was typed is the one in the message.
    let o = arks(&root, &["-c", "alias.q=r", "-c", "alias.r=none", "q"]);
    assert!(err(&o).contains("alias 'q' failed; 'none'"), "{}", err(&o));
}

#[test]
fn options_that_change_the_environment_are_refused_in_an_alias() {
    let (_dir, root) = repo();
    let refused = "fatal: alias 'q' changes environment variables.\nYou can use '!git' in the alias to do this\n";
    for option in [
        "-P",
        "--no-pager",
        "-C d",
        "--git-dir=.git",
        "--work-tree=.",
        "--bare",
        "--namespace=a",
        "--no-replace-objects",
        "--literal-pathspecs",
    ] {
        let (code, said) = run(&root, &format!("{option} version"), &[]);
        assert_eq!((code, said.as_str()), (Some(128), refused), "{option}");
    }
    let (code, said) = run(&root, "--foo version", &[]);
    assert_eq!(code, Some(129));
    assert!(said.starts_with("unknown option: --foo\n"), "{said}");
    let (code, said) = run(&root, "-p", &[]);
    assert_eq!(
        (code, said.as_str()),
        (Some(128), "fatal: empty alias for q\n")
    );
    // These stay.
    for option in ["-p", "-c a.b=c", "--config-env=a.b=PATH"] {
        let (code, said) = run(&root, &format!("{option} version"), &[]);
        assert_eq!(code, Some(0), "{option}: {said}");
    }
}

/// git 2.56.1 has `alias.<name>.command`; 2.43.0 does not know it.
#[test]
fn an_alias_has_a_second_form_and_the_later_one_counts() {
    let (_dir, root) = repo();
    let q = |settings: &[&str], name: &str| {
        let mut args = Vec::new();
        for setting in settings {
            args.extend(["-c", setting]);
        }
        args.push(name);
        let o = arks(&root, &args);
        let said = String::from_utf8_lossy(&o.stdout).trim().to_string();
        (o.status.code(), said)
    };
    let branch = "alias.q.command=rev-parse --abbrev-ref HEAD";
    let plain = "alias.q=rev-parse --is-bare-repository";
    assert_eq!(q(&[branch], "q"), (Some(0), "main".into()));
    assert_eq!(q(&[plain, branch], "q"), (Some(0), "main".into()));
    assert_eq!(q(&[branch, plain], "q"), (Some(0), "false".into()));
    // The middle part has a case, the plain name has none.
    assert_eq!(q(&[branch], "Q").0, Some(1));
    assert_eq!(q(&[plain], "Q"), (Some(0), "false".into()));
    let o = arks(&root, &["-c", "alias.q", "q"]);
    assert_eq!(o.status.code(), Some(128));
    assert!(err(&o).starts_with("error: missing value for 'alias.q'\nfatal: "));
}

#[test]
#[cfg_attr(
    windows,
    ignore = "a program without shell characters runs through the shell there"
)]
fn a_shell_alias_that_cannot_run_names_the_program() {
    let (_dir, root) = repo();
    let missing = "No such file or directory";
    let (code, said) = run(&root, "!no-such-program", &["1"]);
    let want = format!(
        "error: cannot run no-such-program: {missing}\nfatal: while expanding alias 'q': 'no-such-program': {missing}\n"
    );
    assert_eq!((code, said), (Some(128), want));
    let (code, said) = run(&root, "!./d/f", &[]);
    let want = "fatal: cannot exec './d/f': Permission denied\nfatal: while expanding alias 'q': './d/f': Permission denied\n";
    assert_eq!((code, said.as_str()), (Some(128), want));
    // With a character for the shell the shell answers.
    assert_eq!(run(&root, "!no-such-program 1", &[]).0, Some(127));
    // A signal is named, but not the one of a closed pipe.
    let (code, said) = run(&root, "!kill -TERM $$", &[]);
    assert_eq!(code, Some(143));
    assert_eq!(said, "error: kill -TERM $$ died of signal 15\n");
    assert_eq!(
        run(&root, "!kill -PIPE $$", &[]),
        (Some(141), String::new())
    );
}

#[test]
fn a_shell_alias_finds_its_repository_from_where_it_runs() {
    let (_dir, root) = repo();
    let show = "alias.q=!echo \"[${GIT_PREFIX-unset}|${GIT_DIR-unset}|$(test -d d && echo top)]\"";
    let q = |cwd: &Path, options: &[&str]| {
        let mut args = options.to_vec();
        args.extend(["-c", show, "q"]);
        out(cwd, &args).trim().to_string()
    };
    assert_eq!(q(&root, &[]), "[|unset|top]");
    assert_eq!(q(&root.join("d"), &[]), "[d/|unset|top]");
    assert_eq!(q(&root.join(".git"), &[]), "[|.|]");
    assert_eq!(q(root.parent().unwrap(), &[]), "[|unset|]");
    assert_eq!(q(&root, &["--git-dir=.git"]), "[|.git|top]");
    assert_eq!(q(&root, &["--work-tree=."]), "[|.git|top]");
    // Without a work tree of its own the alias stays where it was called.
    assert_eq!(q(&root.join("d"), &["--git-dir=../.git"]), "[|../.git|]");

    let told =
        "alias.q=!echo \"$GIT_NO_REPLACE_OBJECTS $GIT_OPTIONAL_LOCKS $GIT_CONFIG_PARAMETERS\"";
    let mut args = vec!["--no-replace-objects", "--no-optional-locks", "-c", "a.b=c"];
    args.extend(["-c", told, "q"]);
    let said = out(&root, &args);
    assert!(said.starts_with("1 0 'a.b'='c' "), "{said}");
}
