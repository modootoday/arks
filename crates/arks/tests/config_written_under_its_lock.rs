//! Commands that change a configuration file take `<file>.lock` first. With the lock of another
//! process, or in a directory where no lock can be made, they change nothing. Every row runs with
//! stock Git too, on a copy of its own.
//! Cite: <https://git-scm.com/docs/git-remote>, <https://git-scm.com/docs/git-branch>,
//! <https://git-scm.com/docs/git-maintenance>, <https://git-scm.com/docs/git-submodule>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
/// The files that hold settings, below the root of a copy.
const FILES: &[&str] = &[
    "r/.git/config",
    "r/.git/real",
    "r/.git/modules/p/config",
    "r/.gitmodules",
    "global",
];

/// `text` with the name of the directory `root` written as `ROOT`. Only the name: programs can
/// write the path before it in another form, and it is the same for every copy.
fn in_root(text: &[u8], root: &Path) -> String {
    let name = root.file_name().unwrap().to_string_lossy().into_owned();
    String::from_utf8_lossy(text)
        .replace('\\', "/")
        .replace(&name, "ROOT")
}

fn command(program: &str, root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    command
        .args(args)
        .current_dir(root.join("r"))
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("global"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    command
}

/// Exit code, standard output and standard error. An empty line of advice ends with a space in
/// one git and not in the other.
fn run(program: &str, root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = command(program, root, args).output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        in_root(&out.stdout, root),
        in_root(&out.stderr, root).replace("hint: \n", "hint:\n"),
    )
}

fn git(root: &Path, args: &[&str]) {
    let (code, _, why) = run("git", root, args);
    assert_eq!(code, 0, "git {args:?}: {why}");
}

/// Where the submodule is said to be. Nothing asks for it.
const URL: &str = "https://example.com/p";

/// The repository `r` with the remotes `origin` and `w`, the branches `side`, which follows
/// `origin/main`, and `plain`, and the submodule `p`.
fn setup() -> TempDir {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("global"), "").unwrap();
    fs::create_dir(root.join("r")).unwrap();
    git(root, &["init", "-q", "-b", "main", "../src"]);
    for args in [
        &["commit", "-q", "--allow-empty", "-m", "one"][..],
        &["branch", "more"],
    ] {
        git(root, &[&["-C", "../src"], args].concat());
    }
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["submodule", "--quiet", "add", "../src", "p"],
        &["config", "-f", ".gitmodules", "submodule.p.url", URL],
        &["add", ".gitmodules"],
        &["commit", "-q", "-m", "one"],
        &["remote", "add", "origin", "../src"],
        &["remote", "add", "w", "../src"],
        &["fetch", "-q", "origin"],
        &["branch", "-q", "--track", "side", "origin/main"],
        &["branch", "-q", "plain"],
        &["config", "branch.side.description", "text"],
    ] {
        git(root, args);
    }
    temp
}

fn files(root: &Path) -> Vec<String> {
    let text = |name: &&str| match fs::read(root.join(name)) {
        Ok(text) => format!("{name}\n{}", in_root(&text, root)),
        Err(_) => format!("{name}: none"),
    };
    FILES.iter().map(text).collect()
}

/// Every row of `rows` on a copy of its own, after `before`: the answer and the files are those
/// of git, and `after` holds.
fn as_git(before: impl Fn(&Path), rows: &[&[&str]], after: impl Fn(&Path)) {
    for args in rows {
        let [ours, theirs] = [ARKS, "git"].map(|program| {
            let temp = setup();
            before(temp.path());
            let answer = run(program, temp.path(), args);
            after(temp.path());
            (answer, files(temp.path()))
        });
        assert_eq!(ours, theirs, "{args:?}");
    }
}

/// The lock of another process beside `name`. It stays after every command.
fn locked(name: &str, rows: &[&[&str]]) {
    let lock = format!("{name}.lock");
    as_git(
        |root| fs::write(root.join(&lock), "of another\n").unwrap(),
        rows,
        |root| assert_eq!(fs::read(root.join(&lock)).unwrap(), b"of another\n"),
    );
}

const REMOTE: &[&[&str]] = &[
    &["remote", "add", "n", "u"],
    &["remote", "add", "-t", "a", "-t", "b", "--no-tags", "n", "u"],
    &["remote", "add", "--mirror=push", "n", "u"],
    &["remote", "add", "origin", "u"],
    &["remote", "set-url", "origin", "z"],
    &["remote", "set-url", "--push", "origin", "z"],
    &["remote", "set-url", "--add", "origin", "z"],
    &["remote", "set-url", "origin", "z", "src"],
    &["remote", "set-url", "--delete", "origin", "src"],
    &["remote", "set-url", "none", "z"],
    &["remote", "set-branches", "origin", "main"],
    &["remote", "set-branches", "--add", "origin", "more"],
    &["remote", "rename", "w", "q"],
    &["remote", "remove", "origin"],
    &["remote", "remove", "w"],
];

const BRANCH: &[&[&str]] = &[
    &["branch", "-u", "origin/main", "plain"],
    &["branch", "--unset-upstream", "side"],
    &["branch", "--track", "t", "origin/main"],
    &["fetch", "-q", "--set-upstream", "origin", "main"],
];

const SUBMODULE: &[&[&str]] = &[
    &["submodule", "sync"],
    &["submodule", "deinit", "-f", "p"],
    &["submodule", "set-url", "p", "https://example.com/more"],
    &["submodule", "set-branch", "-b", "more", "p"],
];

#[test]
fn with_the_lock_of_another_process_the_remotes_stay() {
    locked("r/.git/config", REMOTE);
}

#[test]
fn with_the_lock_of_another_process_the_upstream_stays() {
    locked("r/.git/config", BRANCH);
}

#[test]
fn with_the_lock_of_another_process_the_settings_of_a_submodule_stay() {
    locked("r/.git/config", SUBMODULE);
    locked("r/.git/config", &[&["submodule", "add", "../src", "p3"]]);
    locked("r/.git/modules/p/config", SUBMODULE);
    locked("r/.gitmodules", SUBMODULE);
}

#[test]
fn without_the_lock_the_changes_are_those_of_git() {
    as_git(|_| (), REMOTE, |_| ());
    as_git(|_| (), BRANCH, |_| ());
    as_git(|_| (), SUBMODULE, |_| ());
}

/// Only the answers: git writes `maintenance.auto` as well, and arks does not yet.
#[test]
fn maintenance_does_not_write_a_locked_file() {
    let register = ["maintenance", "register"];
    let unregister = ["maintenance", "unregister"];
    for (lock, registered, args) in [
        ("r/.git/config.lock", false, &register[..]),
        ("global.lock", false, &register[..]),
        ("global.lock", true, &unregister[..]),
        (
            "global.lock",
            true,
            &["maintenance", "unregister", "--force"],
        ),
    ] {
        let [ours, theirs] = [ARKS, "git"].map(|program| {
            let temp = setup();
            let root = temp.path();
            if registered {
                git(root, &register);
            }
            fs::write(root.join(lock), "").unwrap();
            let before = fs::read(root.join("global")).unwrap();
            let (code, out, why) = run(program, root, args);
            assert!(root.join(lock).exists(), "{program} {args:?}");
            assert_eq!(fs::read(root.join("global")).unwrap(), before);
            // One git says the same line more than once.
            let mut lines: Vec<_> = why.lines().map(str::to_string).collect();
            lines.dedup();
            (code, out, lines)
        });
        assert_eq!(ours, theirs, "{args:?} with {lock}");
    }
}

#[test]
fn refs_migrate_changes_no_ref_when_the_configuration_is_locked() {
    let temp = setup();
    let root = temp.path();
    let lock = root.join("r/.git/config.lock");
    fs::write(&lock, "").unwrap();
    let before = files(root);
    let (code, _, why) = run(
        ARKS,
        root,
        &["refs", "migrate", "--ref-format=reftable", "--no-reflog"],
    );
    assert_ne!(code, 0);
    assert!(why.contains("could not lock config file"), "{why}");
    assert_eq!(files(root), before);
    assert!(!root.join("r/.git/reftable").exists());
    assert!(root.join("r/.git/refs/heads/main").is_file());
    assert!(lock.exists());
}

/// git 2.56.1 says the first line three times, 2.43.0 once.
#[test]
fn init_again_ends_when_the_configuration_is_locked() {
    let [ours, theirs] = [ARKS, "git"].map(|program| {
        let temp = setup();
        let root = temp.path();
        let before = files(root);
        fs::write(root.join("r/.git/config.lock"), "").unwrap();
        let (code, out, why) = run(program, root, &["init"]);
        assert_eq!(files(root), before);
        let mut lines: Vec<String> = why.lines().map(String::from).collect();
        lines.dedup();
        (code, out, lines)
    });
    assert_eq!(ours, theirs);
    assert_eq!(ours.0, 128);
}

/// Stock Git has no such command. When the settings are there already, nothing is written and
/// the lock does not matter.
#[test]
fn lfs_install_does_not_write_a_locked_file() {
    let temp = setup();
    let root = temp.path();
    let (config, lock) = (root.join("r/.git/config"), root.join("r/.git/config.lock"));
    let before = fs::read(&config).unwrap();
    fs::write(&lock, "").unwrap();
    let install = &["lfs", "install", "--local"][..];
    let (code, out, why) = run(ARKS, root, install);
    assert_eq!((code, &*out), (255, ""), "{why}");
    assert!(why.contains("could not lock config file"), "{why}");
    assert_eq!(fs::read(&config).unwrap(), before);
    fs::remove_file(&lock).unwrap();
    assert_eq!(run(ARKS, root, install).0, 0);
    let after = fs::read(&config).unwrap();
    assert!(after.starts_with(&before) && after.len() > before.len());
    fs::write(&lock, "").unwrap();
    assert_eq!(run(ARKS, root, install).0, 0);
    assert_eq!(fs::read(&config).unwrap(), after);
}

/// Eight processes at once, each until its command has ended with 0: no change is lost.
#[test]
fn commands_at_the_same_time_lose_no_change() {
    let temp = setup();
    let root = temp.path();
    std::thread::scope(|scope| {
        for i in 0..8 {
            scope.spawn(move || {
                let (name, value) = (format!("n{i}"), format!("u{i}"));
                let key = format!("probe.k{i}");
                let spec = format!("b{i}");
                for args in [
                    &["remote", "add", &name, &value][..],
                    &["config", &key, &value],
                    &["remote", "set-branches", "--add", "w", &spec],
                    &["remote", "set-url", "--push", &name, &value],
                ] {
                    for turn in 1.. {
                        let (code, _, why) = run(ARKS, root, args);
                        if code == 0 {
                            break;
                        }
                        // Windows also refuses a name that is about to go.
                        // `remote` writes the file in place: who reads it just then finds an
                        // empty file, or one that ends within a line.
                        let busy = why.contains("could not lock config file")
                            || why.contains("No such remote")
                            || why.contains("bad config line");
                        assert!(busy && turn < 5000, "{args:?}: {code} {why}");
                    }
                }
            });
        }
    });
    let config = fs::read_to_string(root.join("r/.git/config")).unwrap();
    for i in 0..8 {
        for line in [
            format!("[remote \"n{i}\"]"),
            format!("\turl = u{i}"),
            format!("\tpushurl = u{i}"),
            format!("\tk{i} = u{i}"),
            format!("\tfetch = +refs/heads/b{i}:refs/remotes/w/b{i}"),
        ] {
            let count = config.lines().filter(|l| **l == line).count();
            assert_eq!(count, 1, "{line:?} in\n{config}");
        }
    }
    assert!(!root.join("r/.git/config.lock").exists());
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn a_configuration_that_is_a_link_in_the_repository_stays_one() {
        let link = |root: &Path| {
            let dir = root.join("r/.git");
            fs::rename(dir.join("config"), dir.join("real")).unwrap();
            symlink("real", dir.join("config")).unwrap();
        };
        let still = |root: &Path| {
            assert!(root.join("r/.git/config").is_symlink());
            assert!(!root.join("r/.git/real.lock").exists());
            assert!(!root.join("r/.git/config.lock").exists());
        };
        let config: &[&[&str]] = &[
            &["config", "a.b", "c"],
            &["config", "--unset", "remote.w.url"],
            &["config", "--rename-section", "remote.w", "remote.q"],
        ];
        for rows in [config, REMOTE, BRANCH, SUBMODULE] {
            as_git(link, rows, still);
        }
        let held = |root: &Path| {
            link(root);
            fs::write(root.join("r/.git/real.lock"), "").unwrap();
        };
        let rows: &[&[&str]] = &[
            &["config", "a.b", "c"],
            &["remote", "add", "n", "u"],
            &["branch", "-u", "origin/main", "plain"],
        ];
        as_git(held, rows, |root| {
            assert!(root.join("r/.git/real.lock").exists());
        });
    }

    #[test]
    fn a_directory_without_the_right_to_write_keeps_its_configuration() {
        let to = |root: &Path, mode| {
            let dir = root.join("r/.git");
            fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
        };
        let rows: &[&[&str]] = &[
            &["remote", "add", "n", "u"],
            &["remote", "set-url", "origin", "z"],
            &["remote", "rename", "w", "q"],
            &["remote", "remove", "w"],
            &["branch", "-u", "origin/main", "plain"],
        ];
        as_git(|root| to(root, 0o555), rows, |root| to(root, 0o755));
    }
}
