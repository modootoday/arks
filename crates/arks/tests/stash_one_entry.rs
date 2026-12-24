//! `stash drop`, `pop`, `apply`, `show` and `branch` take one stash entry.
//!
//! git-stash(1), synopsis: `drop [-q | --quiet] [<stash>]` and the others.
//! <https://git-scm.com/docs/git-stash#_synopsis>
//!
//! The expectations are taken from stock git 2.43.0 and 2.56.1 (host, advisory); each case runs with
//! stock git too when it is installed.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn command(tool: &str, dir: &Path) -> Command {
    let mut c = match tool {
        "arks" => Command::new(env!("CARGO_BIN_EXE_arks")),
        // arks-oracle: stock git is invoked strictly as a test oracle.
        _ => Command::new("git"),
    };
    c.current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

fn tools() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    if git.is_ok_and(|o| o.status.success()) {
        vec!["arks", "git"]
    } else {
        vec!["arks"]
    }
}

fn arks(dir: &Path, args: &[&str]) -> String {
    let out = command("arks", dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "arks {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Two entries: `stash@{1}` makes `f` 2, `stash@{0}` makes it 3.
fn repository() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    fs::write(r.join("f"), "1\n").unwrap();
    arks(r, &["add", "f"]);
    arks(r, &["commit", "-q", "-m", "one"]);
    for text in ["2\n", "3\n"] {
        fs::write(r.join("f"), text).unwrap();
        arks(r, &["stash", "-q"]);
    }
    tmp
}

#[test]
fn two_entries_are_refused() {
    for tool in tools() {
        let tmp = repository();
        let r = tmp.path();
        let entries = arks(r, &["stash", "list"]);
        for verb in [
            &["drop"][..],
            &["drop", "-q"],
            &["pop"],
            &["pop", "--index"],
            &["apply"],
            &["show"],
            &["branch", "b"],
        ] {
            for names in [
                &["stash@{0}", "stash@{1}"][..],
                &["0", "1"],
                &["--", "0", "1"],
                &["0", "--", "1"],
            ] {
                let out = command(tool, r)
                    .arg("stash")
                    .args(verb)
                    .args(names)
                    .output()
                    .unwrap();
                let ctx = format!("{tool} stash {verb:?} {names:?}");
                let given: String = names
                    .iter()
                    .filter(|n| **n != "--")
                    .map(|n| format!(" '{n}'"))
                    .collect();
                let says = format!("Too many revisions specified:{given}\n");
                assert_refused(tool, &out, 128, &says, &ctx);
                assert_eq!(arks(r, &["stash", "list"]), entries, "{ctx}");
                assert_eq!(fs::read_to_string(r.join("f")).unwrap(), "1\n", "{ctx}");
                assert_eq!(arks(r, &["branch", "--show-current"]), "main\n", "{ctx}");
            }
        }
    }
}

/// `--` ends the options; the name after it counts.
#[test]
fn the_entry_after_a_double_dash() {
    for tool in tools() {
        for (args, file, left) in [
            (&["drop", "--", "1"][..], "1\n", 1),
            (&["pop", "--", "1"], "2\n", 1),
            (&["apply", "--", "1"], "2\n", 2),
            (&["branch", "b", "--", "1"], "2\n", 1),
        ] {
            let tmp = repository();
            let r = tmp.path();
            let out = command(tool, r).arg("stash").args(args).output().unwrap();
            let ctx = format!("{tool} stash {args:?}");
            assert_eq!(out.status.code(), Some(0), "{ctx}");
            assert_eq!(fs::read_to_string(r.join("f")).unwrap(), file, "{ctx}");
            assert_eq!(arks(r, &["stash", "list"]).lines().count(), left, "{ctx}");
            if left == 1 {
                let last = arks(r, &["stash", "show", "-p"]);
                assert!(last.ends_with("+3\n"), "{ctx}: {last}");
            }
        }
    }
}

/// arks ends with `code` and says `says`, as a later git. Git 2.43.0 ends with 1 where that one
/// ends with 128.
fn assert_refused(tool: &str, out: &std::process::Output, code: i32, says: &str, ctx: &str) {
    let status = out.status.code();
    if tool == "arks" {
        assert_eq!(status, Some(code), "{ctx}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), says, "{ctx}");
    } else {
        assert!(
            status == Some(code) || status == Some(1),
            "{ctx}: {status:?}"
        );
    }
}

#[test]
fn what_is_no_entry_is_refused() {
    for tool in tools() {
        let tmp = repository();
        let r = tmp.path();
        for (args, code, says) in [
            (
                &["drop", "HEAD"][..],
                128,
                "fatal: 'HEAD' is not a stash-like commit\n",
            ),
            (
                &["drop", "nope"],
                128,
                "error: nope is not a valid reference\n",
            ),
            (
                &["drop", "--", "-x"],
                128,
                "error: -x is not a valid reference\n",
            ),
            (
                &["clear", "0"],
                128,
                "error: git stash clear with arguments is unimplemented\n",
            ),
        ] {
            let out = command(tool, r).arg("stash").args(args).output().unwrap();
            let ctx = format!("{tool} stash {args:?}");
            assert_refused(tool, &out, code, says, &ctx);
            assert_eq!(arks(r, &["stash", "list"]).lines().count(), 2, "{ctx}");
        }
    }
}

/// Entries `stash@{1}` (branch `one`, tag `tag`, `plain` is a tag of an ordinary commit) and `stash@{0}`; `gone` is no longer listed.
#[cfg(unix)]
const NAMED: &str = "set -e; git init -q -b main .; echo 1 > f; git add f; git commit -qm base
git branch side; for n in 2 3 4; do echo $n > f; git stash -q; done
git branch gone stash@{0}; git stash drop -q
git branch one stash@{1}; git tag -a -m t tag stash@{1}; git tag -a -m p plain main; echo n > n; git stash -q -u";

#[cfg(unix)]
const NAMES: &[&str] = &[
    "",
    "stash",
    "refs/stash",
    "stash@{1}",
    "refs/stash@{2}",
    "1",
    "02",
    "9",
    "stash@{9}",
    "one",
    "$(git rev-parse one)",
    "$(git rev-parse --short=9 one)",
    "tag",
    "plain",
    "gone",
    "HEAD",
    "HEAD:f",
    "stash@{0}^3",
    "stash@{1}^{}",
    "stash^{commit}",
    "side",
    "nosuch",
    "0 1",
];

#[cfg(unix)]
const COMMANDS: &[&str] = &[
    "apply",
    "apply -q",
    "apply --index",
    "pop",
    "pop -q --index",
    "drop",
    "drop -q",
    "show",
    "show -p",
    "branch nb",
    "store -m m",
];

#[cfg(unix)]
const LEFT: &str = "cat f; ls; git ls-files -s; git stash list; git symbolic-ref HEAD
git rev-parse HEAD; git for-each-ref";

#[cfg(unix)]
fn sh(tool: &str, dir: &Path, script: &str) -> (Option<i32>, String, String) {
    let program = match tool {
        "arks" => env!("CARGO_BIN_EXE_arks"),
        _ => "git",
    };
    let mut c = command(tool, dir);
    let path = std::mem::replace(&mut c, Command::new("sh"));
    for (key, value) in path.get_envs() {
        match value {
            Some(v) => c.env(key, v),
            None => c.env_remove(key),
        };
    }
    let out = c
        .args(["-c", script])
        .current_dir(dir)
        .env("P", program)
        .env("HOME", dir)
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// Every way to name an entry, also when there is none.
#[cfg(unix)]
#[test]
fn names_as_in_stock_git() {
    if tools().len() < 2 {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for cleared in [false, true] {
        for name in NAMES {
            for command in COMMANDS {
                if (*command, *name) == ("store -m m", "tag") {
                    // Git then lists no entry until the next `git stash`; arks lists them.
                    continue;
                }
                let run = |tool: &str| {
                    let tmp = TempDir::new().unwrap();
                    let (code, _, err) = sh(tool, tmp.path(), NAMED);
                    assert_eq!(code, Some(0), "{err}");
                    if cleared {
                        sh(tool, tmp.path(), "git stash clear");
                    }
                    let mut said = sh(tool, tmp.path(), &format!("$P stash {command} {name}"));
                    // Git 2.43.0 ends with 1 where a later one ends with 128.
                    said.0 = said.0.map(|code| code.min(1));
                    (said, sh(tool, tmp.path(), LEFT))
                };
                let (git, arks) = (run("git"), run("arks"));
                if git != arks {
                    wrong += &format!(
                        "==== {command} {name} (cleared: {cleared})\n git {git:?}\narks {arks:?}\n"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
