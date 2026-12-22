//! An uncommitted change of the executable bit is a local change: what would write over it
//! refuses and keeps it, unless `core.fileMode` is false.
//!
//! <https://git-scm.com/docs/git-merge#_pre_merge_checks>,
//! <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corefileMode>.
//!
//! Each case runs with stock git too when it is installed.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("GIT_EDITOR", "true")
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

fn chmod(dir: &Path, name: &str, mode: u32) {
    fs::set_permissions(dir.join(name), fs::Permissions::from_mode(mode)).unwrap();
}

fn executable(dir: &Path, name: &str) -> bool {
    let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode();
    mode & 0o100 != 0
}

fn commit(dir: &Path, name: &str, text: &str) {
    fs::write(dir.join(name), text).unwrap();
    arks(dir, &["add", name]);
    arks(dir, &["commit", "-q", "-m", text]);
}

/// `side` changes `f`. `main` stands still, or changes `other`.
fn repository(ahead: bool) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    commit(r, "other", "1");
    commit(r, "f", "1");
    arks(r, &["checkout", "-q", "-b", "side"]);
    commit(r, "f", "2");
    let patch = arks(r, &["format-patch", "-1", "--stdout"]);
    fs::write(r.join(".git/p.patch"), patch).unwrap();
    arks(r, &["checkout", "-q", "main"]);
    if ahead {
        commit(r, "other", "2");
    }
    tmp
}

const COMMANDS: [&[&str]; 12] = [
    &["merge", "side"],
    &["merge", "--no-ff", "side"],
    &["merge", "--squash", "side"],
    &["merge", "-s", "resolve", "side"],
    &["cherry-pick", "side"],
    &["cherry-pick", "--ff", "side"],
    &["checkout", "side"],
    &["switch", "side"],
    &["rebase", "side"],
    &["pull", "-q", "--no-rebase", ".", "side"],
    &["pull", "-q", "--rebase", ".", "side"],
    &["reset", "--keep", "side"],
];

fn refused(tool: &str, dir: &Path, args: &[&str], ctx: &str) {
    let head = arks(dir, &["rev-parse", "HEAD"]);
    let out = command(tool, dir).args(args).output().unwrap();
    assert!(!out.status.success(), "{ctx}");
    assert!(executable(dir, "f"), "{ctx}");
    assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), "1", "{ctx}");
    assert_eq!(arks(dir, &["rev-parse", "HEAD"]), head, "{ctx}");
}

#[test]
fn an_unstaged_change_is_kept() {
    for args in COMMANDS {
        for ahead in [true, false] {
            for tool in tools() {
                let tmp = repository(ahead);
                chmod(tmp.path(), "f", 0o755);
                refused(tool, tmp.path(), args, &format!("{tool} {args:?} {ahead}"));
            }
        }
    }
}

#[test]
fn a_staged_change_is_kept() {
    let am: &[&str] = &["am", ".git/p.patch"];
    for args in COMMANDS.into_iter().chain([am]) {
        for tool in tools() {
            let tmp = repository(true);
            let r = tmp.path();
            chmod(r, "f", 0o755);
            arks(r, &["add", "f"]);
            let ctx = format!("{tool} {args:?}");
            refused(tool, r, args, &ctx);
            assert_eq!(arks(r, &["status", "--porcelain"]), "M  f\n", "{ctx}");
        }
    }
}

#[test]
fn revert_keeps_it() {
    for tool in tools() {
        let tmp = repository(false);
        let r = tmp.path();
        commit(r, "f", "0");
        commit(r, "f", "1");
        chmod(r, "f", 0o755);
        refused(tool, r, &["revert", "--no-edit", "HEAD"], tool);
    }
}

#[test]
fn stash_pop_keeps_it() {
    for tool in tools() {
        let tmp = repository(false);
        let r = tmp.path();
        fs::write(r.join("f"), "stashed").unwrap();
        arks(r, &["stash", "-q"]);
        chmod(r, "f", 0o755);
        refused(tool, r, &["stash", "pop"], tool);
        assert_ne!(arks(r, &["stash", "list"]), "", "{tool}");
    }
}

/// With `core.fileMode` false the bit does not count.
#[test]
fn without_file_mode_nothing_is_refused() {
    for args in COMMANDS.iter().filter(|args| args[0] != "reset") {
        for tool in tools() {
            let tmp = repository(true);
            let r = tmp.path();
            arks(r, &["config", "core.fileMode", "false"]);
            chmod(r, "f", 0o755);
            let out = command(tool, r).args(*args).output().unwrap();
            let ctx = format!("{tool} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            assert!(out.status.success(), "{ctx}");
            assert_eq!(fs::read_to_string(r.join("f")).unwrap(), "2", "{ctx}");
        }
    }
}

/// A file that only our side changed is not written, so a local change there does not stop
/// the merge, and it stays.
#[test]
fn a_change_where_the_merge_does_not_write_is_kept() {
    for args in [
        &["merge", "side"][..],
        &["merge", "--squash", "side"],
        &["cherry-pick", "side"],
        &["pull", "-q", "--no-rebase", ".", "side"],
    ] {
        for tool in tools() {
            let tmp = repository(true);
            let r = tmp.path();
            fs::write(r.join("other"), "edit").unwrap();
            chmod(r, "other", 0o755);
            let out = command(tool, r).args(args).output().unwrap();
            let ctx = format!("{tool} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            assert!(out.status.success(), "{ctx}");
            assert!(executable(r, "other"), "{ctx}");
            assert_eq!(
                fs::read_to_string(r.join("other")).unwrap(),
                "edit",
                "{ctx}"
            );
            assert_eq!(fs::read_to_string(r.join("f")).unwrap(), "2", "{ctx}");
        }
    }
}
