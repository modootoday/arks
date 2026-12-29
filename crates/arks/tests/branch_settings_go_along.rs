//! The section `branch.<name>` of the configuration when the branch is renamed, copied or
//! deleted: exit code, messages, branches and the whole file as stock Git leaves them.
//! Cite: <https://git-scm.com/docs/git-branch>, `-m`, `-c`, `-d`.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const STOCK_GIT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");

fn run(program: &str, dir: &Path, args: &[&str]) -> (i32, String, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", STOCK_GIT)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (
        out.status.code().unwrap_or(-1),
        text(&out.stdout),
        text(&out.stderr),
    )
}

/// A repository with one commit, the branches of `NAMES` and `settings` at the end of its
/// configuration. With `locked`, another process holds the lock of the file.
fn repository(settings: &str, locked: bool) -> TempDir {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let git = |args: &[&str]| {
        let (code, _, why) = run("git", dir, args);
        assert_eq!(code, 0, "git {args:?}: {why}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    for name in NAMES {
        git(&["branch", name]);
    }
    let config = dir.join(".git/config");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text + settings).unwrap();
    if locked {
        fs::write(dir.join(".git/config.lock"), "").unwrap();
    }
    temp
}

const NAMES: &[&str] = &["x", "y", "Big", "feat/a.b"];
const PLAIN: &str = "[branch \"x\"]\n\tremote = o\n\tmerge = refs/heads/main\n";
const BOTH: &str = "[branch \"y\"]\n\tremote = other\n[branch \"x\"]\n\tremote = o\n\
                    \t; inside\n\n[a]\n\tb = c\n[branch \"x\"]\n\trebase = true\n";
const ONE_LINE: &str = "[branch \"x\"] remote = o\n\tmerge = refs/heads/main\n";
const OLD_FORM: &str = "[branch.x]\n\tremote = o\n";
const NO_LAST_NEWLINE: &str = "[branch \"x\"]\n\tremote = o";
const OTHER_NAMES: &str = "[branch \"big\"]\n\tremote = small\n[branch \"Big\"]\n\tremote = o\n\
                           [branch \"feat/a.b\"]\n\tremote = d\n[branch \"main\"]\n\tremote = m\n";

const ON_X: &[&[&str]] = &[
    &["branch", "-m", "x", "new"],
    &["branch", "-m", "x", "New/a.b"],
    &["branch", "-m", "x", "y"],
    &["branch", "-M", "x", "y"],
    &["branch", "-M", "x", "x"],
    &["branch", "-c", "x", "new"],
    &["branch", "-C", "x", "y"],
    &["branch", "-C", "x", "x"],
    &["branch", "-d", "x"],
    &["branch", "-D", "x", "y"],
    &["branch", "-m", "none", "new"],
];
const ON_OTHERS: &[&[&str]] = &[
    &["branch", "-m", "Big", "new"],
    &["branch", "-D", "Big"],
    &["branch", "-c", "feat/a.b", "feat/c.d"],
    &["branch", "-m", "trunk"],
    &["branch", "-c", "trunk"],
];

fn as_git_does(settings: &str, locked: bool, commands: &[&[&str]]) {
    for args in commands {
        let after = |program: &str| {
            let temp = repository(settings, locked);
            let said = run(program, temp.path(), args);
            let config = fs::read_to_string(temp.path().join(".git/config")).unwrap();
            let branches = ["for-each-ref", "--format=%(refname) %(objectname)"];
            (said, config, run("git", temp.path(), &branches).1)
        };
        let (git, arks) = (after("git"), after(ARKS));
        assert_eq!(arks, git, "{args:?} with {settings:?}");
    }
}

#[test]
fn the_section_goes_with_the_branch() {
    for settings in ["", PLAIN, BOTH, ONE_LINE, OLD_FORM, NO_LAST_NEWLINE] {
        as_git_does(settings, false, ON_X);
    }
    as_git_does(OTHER_NAMES, false, ON_OTHERS);
}

#[test]
fn a_locked_configuration_is_told_and_stays() {
    as_git_does(PLAIN, true, ON_X);
    as_git_does("", true, ON_X);
}
