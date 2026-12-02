//! Integration tests for `arks lock inspect` and `arks lock clear --stale` PID liveness.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(dir: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Lock Test")
        .env("GIT_AUTHOR_EMAIL", "locktest@example.com")
        .env("GIT_COMMITTER_NAME", "Lock Test")
        .env("GIT_COMMITTER_EMAIL", "locktest@example.com")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn ok_arks(dir: &Path, args: &[&str]) -> String {
    let out = run_arks(dir, args);
    assert!(
        out.status.success(),
        "arks {:?} failed (rc={:?}):\nstdout={}\nstderr={}",
        args,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn lock_inspect_and_clear_distinguish_dead_zero_and_unknown_locks() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    ok_arks(&repo, &["init", "-b", "main"]);

    let heads_dir = repo.join(".git/refs/heads");
    fs::create_dir_all(&heads_dir).unwrap();
    let stale_lock = heads_dir.join("dead-sentinel.lock");
    let zero_lock = heads_dir.join("zero-pid.lock");
    let unknown_lock = heads_dir.join("opaque.lock");

    fs::write(&stale_lock, format!("{}\n", u32::MAX - 1)).unwrap();
    fs::write(&zero_lock, "0\n").unwrap();
    fs::write(&unknown_lock, "opaque-lock-payload\n").unwrap();

    let inspect_out = ok_arks(&repo, &["lock", "inspect"]);
    let stale_line = inspect_out
        .lines()
        .find(|l| l.contains("dead-sentinel.lock"))
        .unwrap_or_else(|| panic!("missing dead-sentinel.lock in:\n{inspect_out}"));
    assert!(
        stale_line.contains("dead") && stale_line.contains("stale-candidate"),
        "unexpected dead-sentinel line: {stale_line}"
    );

    let zero_line = inspect_out
        .lines()
        .find(|l| l.contains("zero-pid.lock"))
        .unwrap_or_else(|| panic!("missing zero-pid.lock in:\n{inspect_out}"));
    assert!(
        zero_line.contains("dead") && zero_line.contains("stale-candidate"),
        "unexpected zero-pid line: {zero_line}"
    );

    let unknown_line = inspect_out
        .lines()
        .find(|l| l.contains("opaque.lock"))
        .unwrap_or_else(|| panic!("missing opaque.lock in:\n{inspect_out}"));
    assert!(
        unknown_line.contains("pid=none") && unknown_line.contains("unknown-liveness"),
        "unexpected opaque.lock line: {unknown_line}"
    );

    ok_arks(
        &repo,
        &["lock", "clear", "--stale", stale_lock.to_str().unwrap()],
    );
    assert!(!stale_lock.exists(), "dead-sentinel.lock must be removed");

    ok_arks(
        &repo,
        &["lock", "clear", "--stale", zero_lock.to_str().unwrap()],
    );
    assert!(!zero_lock.exists(), "zero-pid.lock must be removed");

    let deny_unknown = run_arks(
        &repo,
        &["lock", "clear", "--stale", unknown_lock.to_str().unwrap()],
    );
    assert!(
        !deny_unknown.status.success(),
        "unknown-liveness lock must refuse without --force-stale"
    );
    assert!(unknown_lock.exists(), "unknown-liveness lock must remain");

    ok_arks(
        &repo,
        &[
            "lock",
            "clear",
            "--stale",
            "--force-stale",
            unknown_lock.to_str().unwrap(),
        ],
    );
    assert!(
        !unknown_lock.exists(),
        "--force-stale must clear unknown-liveness lock"
    );
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn lock_inspect_and_clear_protect_live_pid_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    ok_arks(&repo, &["init", "-b", "main"]);

    let live_pid = std::process::id();
    let heads_dir = repo.join(".git/refs/heads");
    fs::create_dir_all(&heads_dir).unwrap();
    let live_lock = heads_dir.join("live-holder.lock");
    let dead_lock = heads_dir.join("stale-holder.lock");
    fs::write(&live_lock, format!("{live_pid}\n")).unwrap();
    fs::write(&dead_lock, format!("{}\n", u32::MAX - 1)).unwrap();

    let inspect_out = ok_arks(&repo, &["lock", "inspect"]);
    let live_line = inspect_out
        .lines()
        .find(|l| l.contains("live-holder.lock"))
        .unwrap_or_else(|| panic!("missing live-holder.lock in:\n{inspect_out}"));
    assert!(
        live_line.contains(&format!("pid={live_pid} live")) && live_line.contains("live-holder"),
        "expected live-holder classification for live PID {live_pid}, got: {live_line}"
    );

    let dead_line = inspect_out
        .lines()
        .find(|l| l.contains("stale-holder.lock"))
        .unwrap_or_else(|| panic!("missing stale-holder.lock in:\n{inspect_out}"));
    assert!(
        dead_line.contains("dead") && dead_line.contains("stale-candidate"),
        "expected stale-candidate classification, got: {dead_line}"
    );

    // `lock clear --stale` with explicit path must refuse live lock and preserve file.
    let deny_explicit = run_arks(
        &repo,
        &["lock", "clear", "--stale", live_lock.to_str().unwrap()],
    );
    assert!(
        !deny_explicit.status.success(),
        "lock clear --stale must refuse live-PID lock"
    );
    assert!(
        live_lock.exists(),
        "live-PID lock must not be deleted without --force-stale"
    );

    // `lock clear --stale` scanning repo must refuse on live lock and preserve it.
    // Note: `fs::read_dir` order determines whether `dead_lock` is cleared before
    // encountering `live_lock`, so `dead_lock`'s post-scan state is unspecified.
    let deny_scan = run_arks(&repo, &["lock", "clear", "--stale"]);
    assert!(
        !deny_scan.status.success(),
        "lock clear --stale scan must refuse when live-PID lock is present"
    );
    assert!(
        live_lock.exists(),
        "live-PID lock must remain after repo-wide lock clear --stale"
    );

    // Explicit dead-PID lock still clears cleanly even while `live_lock` exists
    // (fresh file after `deny_scan` avoids depending on `fs::read_dir` order).
    let explicit_dead_lock = heads_dir.join("explicit-stale-holder.lock");
    fs::write(&explicit_dead_lock, format!("{}\n", u32::MAX - 1)).unwrap();
    ok_arks(
        &repo,
        &[
            "lock",
            "clear",
            "--stale",
            explicit_dead_lock.to_str().unwrap(),
        ],
    );
    assert!(
        !explicit_dead_lock.exists(),
        "dead-PID lock must be removed"
    );
    assert!(
        live_lock.exists(),
        "clearing explicit dead-PID lock must preserve live-PID lock"
    );

    // `--force-stale` overrides live-holder protection when operator explicitly forces it.
    ok_arks(
        &repo,
        &[
            "lock",
            "clear",
            "--stale",
            "--force-stale",
            live_lock.to_str().unwrap(),
        ],
    );
    assert!(
        !live_lock.exists(),
        "--force-stale must allow explicit operator override"
    );
}
