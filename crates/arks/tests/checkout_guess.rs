//! `checkout <name>` when only a remote has the branch: git-checkout(1), `--guess`,
//! `checkout.guess` and `checkout.defaultRemote`. The name of a file can mean the file too, and is refused. Each case
//! has fixed values, and is compared with stock git where that is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Branch Tester")
        .env("GIT_AUTHOR_EMAIL", "branch@example.com")
        .env("GIT_COMMITTER_NAME", "Branch Tester")
        .env("GIT_COMMITTER_EMAIL", "branch@example.com")
        .output()
        .expect("spawn")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// The programs that a case runs with: arks, and git where it is installed.
fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    let mut programs = vec![ARKS];
    programs.extend(git.is_ok_and(|out| out.status.success()).then_some("git"));
    programs
}

/// The remote `origin` has the branches `a` and `far`. The file `a` has a change.
fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a"), "one\n").unwrap();
    fs::write(root.join("b"), "one\n").unwrap();
    ok(root, &["add", "a", "b"]);
    ok(root, &["commit", "-qm", "one"]);
    add_remote(root, "origin");
    fs::write(root.join("a"), "edited\n").unwrap();
    dir
}

fn add_remote(root: &Path, name: &str) {
    ok(root, &["remote", "add", name, "nowhere"]);
    for branch in ["a", "far"] {
        let full = format!("refs/remotes/{name}/{branch}");
        ok(root, &["update-ref", &full, "HEAD"]);
    }
}

/// What a refused command leaves alone.
fn state(root: &Path) -> (String, String, String) {
    (
        fs::read_to_string(root.join("a")).unwrap(),
        ok(root, &["for-each-ref"]),
        fs::read_to_string(root.join(".git/HEAD")).unwrap(),
    )
}

/// `args` ends with 128, says `message` at last, and changes nothing.
fn refused(program: &str, root: &Path, args: &[&str], message: &str) {
    let before = state(root);
    let out = run(program, root, args);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(128), "{program} {args:?}: {said}");
    assert!(said.ends_with(message), "{program} {args:?}: {said}");
    assert_eq!(state(root), before, "{program} {args:?}");
}

/// `args` makes the branch `name` that follows `upstream`, and keeps the change of `a`.
fn followed(program: &str, root: &Path, args: &[&str], name: &str, upstream: &str) {
    let out = run(program, root, args);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{program} {args:?}: {said}");
    let head = ok(root, &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(head, name, "{program} {args:?}");
    let remote = ok(root, &["config", &format!("branch.{name}.remote")]);
    let merge = ok(root, &["config", &format!("branch.{name}.merge")]);
    assert_eq!(format!("{remote} {merge}"), upstream, "{program} {args:?}");
    let file = fs::read_to_string(root.join("a")).unwrap();
    assert_eq!(file, "edited\n", "{program} {args:?}");
}

const BOTH: &str = "could be both a local file and a tracking branch.\n\
                    Please use -- (and optionally --no-guess) to disambiguate\n";

#[test]
fn the_name_of_a_file_is_refused() {
    for program in programs() {
        let dir = repository();
        let root = dir.path();
        for option in ["-q", "-f", "-m", "-l", "--ours", "--no-overlay", "--detach"] {
            refused(program, root, &["checkout", option, "a"], BOTH);
        }
        refused(program, root, &["checkout", "a"], BOTH);
        // The file need not be tracked.
        fs::write(root.join("far"), "mine\n").unwrap();
        refused(program, root, &["checkout", "far"], BOTH);
        refused(program, root, &["checkout", "-f", "far"], BOTH);
        // `--` in front of it, `--no-guess` and a second name mean the file.
        for args in [&["--", "a"][..], &["--no-guess", "a"], &["a", "b"]] {
            fs::write(root.join("a"), "edited\n").unwrap();
            let out = run(program, root, &[&["checkout"], args].concat());
            assert_eq!(out.status.code(), Some(0), "{program} {args:?}");
            assert_eq!(state(root).0, "one\n", "{program} {args:?}");
        }
        assert_eq!(state(root).2, "ref: refs/heads/main\n", "{program}");
    }
}

#[test]
fn a_name_that_a_remote_has() {
    let origin = |name: &str| format!("origin refs/heads/{name}");
    for program in programs() {
        for (args, name) in [
            (&["checkout", "far"][..], "far"),
            (&["checkout", "-l", "far"], "far"),
            (&["checkout", "far", "--"], "far"),
            (&["checkout", "a", "--"], "a"),
            (&["switch", "a"], "a"),
        ] {
            let dir = repository();
            followed(program, dir.path(), args, name, &origin(name));
        }
        let dir = repository();
        let root = dir.path();
        let overlay = "fatal: '--[no]-overlay' cannot be used with switching branches\n";
        let sides = "fatal: '--ours/--theirs' cannot be used with switching branches\n";
        refused(program, root, &["checkout", "--no-overlay", "far"], overlay);
        refused(program, root, &["checkout", "--ours", "far"], sides);
        // Without the refspec nothing says which ref the branch of the remote has here.
        ok(root, &["config", "--unset", "remote.origin.fetch"]);
        let invalid = "fatal: invalid reference: far\n";
        refused(program, root, &["switch", "far"], invalid);
        refused(program, root, &["checkout", "far", "--"], invalid);
    }
}

/// `checkout.guess` counts without an option.
#[test]
fn a_configuration_without_a_guess() {
    let far = "origin refs/heads/far";
    for program in programs() {
        let dir = repository();
        let root = dir.path();
        for value in ["false", "0", "no", ""] {
            ok(root, &["config", "checkout.guess", value]);
            fs::write(root.join("a"), "edited\n").unwrap();
            let invalid = |name: &str| format!("fatal: invalid reference: {name}\n");
            refused(program, root, &["switch", "a"], &invalid("a"));
            refused(program, root, &["switch", "far"], &invalid("far"));
            refused(program, root, &["checkout", "a", "--"], &invalid("a"));
            refused(program, root, &["checkout", "--guess", "a"], BOTH);
            let out = run(program, root, &["checkout", "far"]);
            assert_eq!(out.status.code(), Some(1), "{program} {value}");
            let out = run(program, root, &["checkout", "a"]);
            assert_eq!(out.status.code(), Some(0), "{program} {value}");
            assert_eq!(state(root).0, "one\n", "{program} {value}");
            assert_eq!(state(root).2, "ref: refs/heads/main\n", "{program}");
        }
        fs::write(root.join("a"), "edited\n").unwrap();
        for value in ["true", "2"] {
            ok(root, &["config", "checkout.guess", value]);
            refused(program, root, &["checkout", "a"], BOTH);
        }
        refused(
            program,
            root,
            &["-c", "checkout.guess", "checkout", "a"],
            BOTH,
        );
        // Without a truth value nothing begins, whatever the command names.
        let bad = "fatal: bad boolean config value 'nope' for 'checkout.guess'\n";
        for args in [
            &["checkout", "a"][..],
            &["checkout", "--", "a"],
            &["checkout", "--guess", "far"],
            &["checkout", "--no-guess", "a"],
            &["checkout", "-b", "n"],
            &["checkout", "main"],
            &["switch", "far"],
            &["switch", "main"],
            &["restore", "a"],
            &["-c", "checkout.guess=false", "checkout", "a"],
        ] {
            ok(root, &["config", "checkout.guess", "nope"]);
            refused(program, root, args, bad);
        }
        for command in ["checkout", "switch"] {
            let dir = repository();
            let root = dir.path();
            ok(root, &["config", "checkout.guess", "false"]);
            followed(program, root, &[command, "--guess", "far"], "far", far);
        }
    }
}

#[test]
fn a_name_that_two_remotes_have() {
    let several = "fatal: 'far' matched multiple (2) remote tracking branches\n";
    for program in programs() {
        let dir = repository();
        let root = dir.path();
        add_remote(root, "up");
        refused(program, root, &["checkout", "far"], several);
        refused(program, root, &["switch", "far"], several);
        let several = "fatal: 'a' matched multiple (2) remote tracking branches\n";
        refused(program, root, &["checkout", "a"], several);
        ok(root, &["config", "checkout.defaultRemote", "up"]);
        refused(program, root, &["checkout", "a"], BOTH);
        let up = "up refs/heads/far";
        followed(program, root, &["checkout", "far"], "far", up);
    }
}

/// `refs/` and `remotes/` in front of `<remote>/<branch>` are no part of the name.
#[test]
fn the_long_names_of_a_start() {
    let far = "origin refs/heads/far";
    for program in programs() {
        for (args, name, upstream) in [
            (&["checkout", "-t", "remotes/origin/far"][..], "far", far),
            (&["checkout", "-t", "refs/remotes/origin/far"], "far", far),
            (&["switch", "-t", "remotes/origin/far"], "far", far),
            (&["switch", "-c", "n", "remotes/origin/far"], "n", far),
            (&["checkout", "-b", "n", "remotes/origin/far"], "n", far),
            (&["checkout", "-B", "n", "origin/far"], "n", far),
            (
                &["checkout", "-t", "-b", "n", "heads/main"],
                "n",
                ". refs/heads/main",
            ),
            (
                &["checkout", "-t", "-b", "n", "HEAD"],
                "n",
                ". refs/heads/main",
            ),
            (&["checkout", "-t", "-b", "n"], "n", ". refs/heads/main"),
        ] {
            let dir = repository();
            followed(program, dir.path(), args, name, upstream);
        }
        for command in ["checkout", "switch"] {
            let dir = repository();
            let args = [command, "--no-track", "remotes/origin/far"];
            let out = run(program, dir.path(), &args);
            assert_eq!(out.status.code(), Some(0), "{program} {args:?}");
            let refs = ok(
                dir.path(),
                &["for-each-ref", "refs/heads", "--format=%(refname)"],
            );
            assert_eq!(
                refs, "refs/heads/far\nrefs/heads/main",
                "{program} {args:?}"
            );
            let out = run(ARKS, dir.path(), &["config", "branch.far.remote"]);
            assert_eq!(out.status.code(), Some(1), "{program} {args:?}");
        }
        // What cannot be followed is refused before the branch is there.
        let dir = repository();
        let root = dir.path();
        ok(root, &["tag", "t"]);
        let no_branch = "starting point 't' is not a branch\n";
        refused(
            program,
            root,
            &["checkout", "-t", "-b", "n", "t"],
            no_branch,
        );
        refused(program, root, &["switch", "-t", "-c", "n", "t"], no_branch);
        let short = "fatal: missing branch name; try -b\n";
        refused(program, root, &["checkout", "-t", "remotes/far"], short);
        let taken = "fatal: a branch named 'main' already exists\n";
        refused(program, root, &["checkout", "-t", "refs/heads/main"], taken);
    }
}
