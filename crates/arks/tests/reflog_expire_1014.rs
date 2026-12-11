//! End-to-end CLI tests for `reflog expire`, `reflog delete`, `reflog exists`
//! and the reflog step of `gc` (#1014).
//!
//! Git behaviour: git-reflog(1) <https://git-scm.com/docs/git-reflog>;
//! `gc.reflogExpire` / `gc.reflogExpireUnreachable` in git-config(1)
//! <https://git-scm.com/docs/git-config>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

const DAY: u64 = 86_400;

/// Run arks with the committer clock `days_ago` days in the past.
fn arks_at(cwd: &Path, days_ago: u64, args: &[&str]) -> Output {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Reflog Tester")
        .env("GIT_AUTHOR_EMAIL", "reflog@example.com")
        .env("GIT_COMMITTER_NAME", "Reflog Tester")
        .env("GIT_COMMITTER_EMAIL", "reflog@example.com")
        .env(
            "GIT_COMMITTER_DATE",
            format!("{} +0000", now - days_ago * DAY),
        )
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_EDITOR")
        .env_remove("EDITOR")
        .output()
        .expect("spawn arks")
}

fn arks(cwd: &Path, args: &[&str]) -> Output {
    arks_at(cwd, 0, args)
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

fn fails(root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let o = arks(root, args);
    (
        o.status.code(),
        String::from_utf8_lossy(&o.stderr).trim().to_string(),
    )
}

/// History `c200 - c100 - c60 - c20 - c1`, then a reset to `c20` 50 days ago
/// and a commit `side` on top of it 40 days ago. `c1` is left unreachable.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    for days in [200u64, 100, 60, 20, 1] {
        fs::write(root.join("f"), format!("{days}\n")).unwrap();
        out(&root, &["add", "f"]);
        let subject = format!("c{days}");
        let o = arks_at(&root, days, &["commit", "-qm", &subject]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let o = arks_at(&root, 50, &["reset", "-q", "--hard", "HEAD~1"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = arks_at(&root, 40, &["commit", "-q", "--allow-empty", "-m", "side"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    (dir, root)
}

/// The subjects of a log, oldest first (`commit: c20` -> `c20`).
fn log(root: &Path, name: &str) -> Vec<String> {
    fs::read_to_string(root.join(".git/logs").join(name))
        .unwrap_or_default()
        .lines()
        .map(|l| {
            let msg = l.split_once('\t').map_or("", |(_, m)| m);
            msg.rsplit(": ").next().unwrap_or(msg).to_string()
        })
        .collect()
}

/// `(old, new)` of every line, abbreviated; the null id reads `0`.
fn pairs(root: &Path, name: &str) -> Vec<(String, String)> {
    let short = |hex: &str| {
        if hex.bytes().all(|b| b == b'0') {
            "0".to_string()
        } else {
            hex[..7].to_string()
        }
    };
    fs::read_to_string(root.join(".git/logs").join(name))
        .unwrap_or_default()
        .lines()
        .map(|l| {
            let mut it = l.split(' ');
            (short(it.next().unwrap()), short(it.next().unwrap()))
        })
        .collect()
}

const BOTH: [&str; 2] = ["--expire=90.days.ago", "--expire-unreachable=30.days.ago"];

#[test]
fn expire_drops_old_and_unreachable_entries() {
    let (_dir, root) = repo();
    let all = [
        "c200",
        "c100",
        "c60",
        "c20",
        "c1",
        "moving to HEAD~1",
        "side",
    ];
    assert_eq!(log(&root, "HEAD"), all);

    // A dry run reports and changes nothing.
    let report = out(
        &root,
        &[
            "reflog",
            "expire",
            "-n",
            "--verbose",
            BOTH[0],
            BOTH[1],
            "HEAD",
        ],
    );
    assert_eq!(
        report,
        "prune commit (initial): c200\nprune commit: c100\nkeep commit: c60\nkeep commit: c20\n\
         keep commit: c1\nprune reset: moving to HEAD~1\nkeep commit: side\n"
    );
    assert_eq!(log(&root, "HEAD"), all);

    // Older than 90 days goes; older than 30 days goes when it is not
    // reachable (the reset left `c1`, so its entry names an unreachable
    // commit). `c1` itself is a day old and stays.
    out(&root, &["reflog", "expire", BOTH[0], BOTH[1], "--all"]);
    let kept = ["c60", "c20", "c1", "side"];
    assert_eq!(log(&root, "HEAD"), kept);
    assert_eq!(log(&root, "refs/heads/main"), kept);

    // Only the unreachable cutoff: the old history stays.
    let (_dir, root) = repo();
    out(
        &root,
        &[
            "reflog",
            "expire",
            "--expire=never",
            "--expire-unreachable=now",
            "main",
        ],
    );
    assert_eq!(
        log(&root, "refs/heads/main"),
        ["c200", "c100", "c60", "c20", "side"]
    );
    // A named ref leaves the other logs alone.
    assert_eq!(log(&root, "HEAD"), all);

    // `--rewrite` chains the kept entries, and the test for reachability
    // sees the rewritten old value: `side` now follows `c1` and goes too.
    let (_dir, root) = repo();
    out(
        &root,
        &[
            "reflog",
            "expire",
            "--rewrite",
            BOTH[0],
            BOTH[1],
            "refs/heads/main",
        ],
    );
    assert_eq!(log(&root, "refs/heads/main"), ["c60", "c20", "c1"]);
    let p = pairs(&root, "refs/heads/main");
    assert_eq!(p[0].0, "0");
    assert_eq!(p[1].0, p[0].1);
    assert_eq!(p[2].0, p[1].1);

    // `--expire=now` empties the log and keeps the file.
    out(&root, &["reflog", "expire", "--expire=now", "--all"]);
    assert_eq!(fs::read(root.join(".git/logs/HEAD")).unwrap(), b"");
    assert_eq!(out(&root, &["reflog"]), "");
    out(&root, &["reflog", "exists", "HEAD"]);

    assert_eq!(
        fails(&root, &["reflog", "expire", "--expire=bogus", "--all"]),
        (
            Some(128),
            "fatal: invalid timestamp 'bogus' given to '--expire'".to_string()
        )
    );
    assert_eq!(
        fails(&root, &["reflog", "expire", "nosuch"]),
        (
            Some(255),
            "error: reflog could not be found: 'nosuch'".to_string()
        )
    );
}

#[test]
fn expire_defaults_follow_the_configuration() {
    // Documented defaults: 90 days, and 30 days for unreachable entries.
    let (_dir, root) = repo();
    out(&root, &["reflog", "expire", "--all"]);
    assert_eq!(log(&root, "HEAD"), ["c60", "c20", "c1", "side"]);

    // `gc` runs the same step with the configured cutoffs.
    let (_dir, root) = repo();
    out(&root, &["config", "gc.reflogExpire", "150.days.ago"]);
    out(
        &root,
        &["config", "gc.reflogExpireUnreachable", "45.days.ago"],
    );
    out(&root, &["gc", "-q", "--prune=now"]);
    assert_eq!(log(&root, "HEAD"), ["c100", "c60", "c20", "c1", "side"]);
    out(&root, &["fsck"]);

    let (_dir, root) = repo();
    out(&root, &["config", "gc.reflogExpire", "never"]);
    out(&root, &["config", "gc.reflogExpireUnreachable", "never"]);
    out(&root, &["gc", "-q"]);
    assert_eq!(log(&root, "HEAD").len(), 7);

    // The stash log only expires when a cutoff is given on the command line.
    let (_dir, root) = repo();
    fs::write(root.join("f"), "wip\n").unwrap();
    let o = arks_at(&root, 300, &["stash", "-q"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    out(&root, &["reflog", "expire", "--all"]);
    assert_eq!(log(&root, "refs/stash").len(), 1);
    out(&root, &["reflog", "expire", "--expire=now", "--all"]);
    assert_eq!(log(&root, "refs/stash").len(), 0);
}

#[test]
fn expire_refuses_a_held_logs_lock() {
    let (_dir, root) = repo();
    let lock = root.join(".git/logs/HEAD.lock");
    fs::write(&lock, b"").unwrap();
    let (code, err) = fails(&root, &["reflog", "expire", "--expire=now", "--all"]);
    assert_ne!(code, Some(0));
    assert!(err.contains("MISC-014"), "{err}");
    assert_eq!(log(&root, "HEAD").len(), 7);
    fs::remove_file(&lock).unwrap();
    out(&root, &["reflog", "expire", "--expire=now", "--all"]);
    assert_eq!(log(&root, "HEAD").len(), 0);
    assert!(!lock.exists());
}

#[test]
fn delete_removes_one_entry() {
    let (_dir, root) = repo();
    // `HEAD@{1}` is the reset.
    out(&root, &["reflog", "delete", "HEAD@{1}"]);
    assert_eq!(
        log(&root, "HEAD"),
        ["c200", "c100", "c60", "c20", "c1", "side"]
    );
    // Without `--rewrite` the old values stay as they were written.
    let p = pairs(&root, "HEAD");
    assert_ne!(p[5].0, p[4].1);

    // `--rewrite` repairs the chain.
    out(&root, &["reflog", "delete", "--rewrite", "HEAD@{1}"]);
    assert_eq!(log(&root, "HEAD"), ["c200", "c100", "c60", "c20", "side"]);
    let p = pairs(&root, "HEAD");
    assert_eq!(p[4].0, p[3].1);

    // `--updateref` moves the branch to the newest entry that is left.
    out(&root, &["reflog", "delete", "--updateref", "main@{0}"]);
    assert_eq!(
        out(&root, &["log", "-1", "--format=%s", "main"]).trim(),
        "c20"
    );
    assert_eq!(
        log(&root, "refs/heads/main").last().unwrap(),
        "moving to HEAD~1"
    );

    // An index past the end is not an error.
    out(&root, &["reflog", "delete", "HEAD@{99}"]);
    for (args, message) in [
        (
            &["reflog", "delete", "HEAD"][..],
            "error: not a reflog: HEAD",
        ),
        (
            &["reflog", "delete"][..],
            "error: no reflog specified to delete",
        ),
        (
            &["reflog", "delete", "nosuch@{0}"][..],
            "error: no reflog for 'nosuch@{0}'",
        ),
    ] {
        assert_eq!(fails(&root, args), (Some(255), message.to_string()));
    }
}

#[test]
fn exists_reports_through_the_exit_code() {
    let (_dir, root) = repo();
    out(&root, &["reflog", "exists", "HEAD"]);
    out(&root, &["reflog", "exists", "refs/heads/main"]);
    // No short-name lookup, as in git.
    assert_eq!(
        fails(&root, &["reflog", "exists", "main"]),
        (Some(1), String::new())
    );
    assert_eq!(
        fails(&root, &["reflog", "exists", "refs/heads/nosuch"]),
        (Some(1), String::new())
    );
    assert_eq!(
        fails(&root, &["reflog", "exists"]),
        (Some(129), "usage: git reflog exists <ref>".to_string())
    );
}
