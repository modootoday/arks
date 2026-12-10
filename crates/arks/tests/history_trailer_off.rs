//! Regression tests for `arks.history.trailer` synonyms (`off`/`false`/`no` == `never`).
//! Every Kinetic commit producer must omit `Arks-Change-Id:` when the trailer is disabled.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Trailer Tester")
        .env("GIT_AUTHOR_EMAIL", "trailer@example.com")
        .env("GIT_COMMITTER_NAME", "Trailer Tester")
        .env("GIT_COMMITTER_EMAIL", "trailer@example.com")
        .env("ARKS_ACTOR", "trailer-tester")
        .env("ARKS_PERSONALITY", "arks")
        .output()
        .expect("spawn arks")
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let out = run_arks(cwd, args);
    assert!(
        out.status.success(),
        "arks {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn head_message(cwd: &Path, rev: &str) -> String {
    ok(cwd, &["log", "-1", "--format=%B", rev])
}

fn setup(trailer_value: Option<&str>) -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init", "--kinetic", "-b", "main"]);
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::write(root.join("pkg-a/x"), "1\n").unwrap();
    ok(root, &["add", "pkg-a"]);
    ok(root, &["commit", "-m", "init"]);
    if let Some(v) = trailer_value {
        ok(root, &["config", "arks.history.trailer", v]);
    }
    dir
}

fn lane_commit_message(root: &Path) -> String {
    ok(root, &["lane", "create", "la"]);
    ok(
        root,
        &[
            "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl", "600",
        ],
    );
    fs::write(root.join("pkg-a/x"), "2\n").unwrap();
    ok(root, &["lane", "commit", "la", "-m", "feat: no trailer"]);
    head_message(root, "refs/arks/lanes/la")
}

#[test]
fn trailer_off_synonyms_omit_trailer_on_lane_commit() {
    for value in ["off", "false", "no", "never", "OFF"] {
        let dir = setup(Some(value));
        let msg = lane_commit_message(dir.path());
        assert!(
            !msg.contains("Arks-Change-Id"),
            "arks.history.trailer={value} must omit the trailer on lane commit:\n{msg}"
        );
    }
}

#[test]
fn trailer_default_still_emits_on_lane_commit() {
    let dir = setup(None);
    let msg = lane_commit_message(dir.path());
    assert!(
        msg.contains("Arks-Change-Id:"),
        "default (auto) must emit the trailer on lane commit:\n{msg}"
    );
}

#[test]
fn trailer_off_omits_trailer_on_draft_sandbox_and_swarm_integrate() {
    let dir = setup(Some("off"));
    let root = dir.path();

    fs::write(root.join("pkg-a/d.txt"), "draft\n").unwrap();
    ok(root, &["draft", "-m", "feat: draft no trailer"]);
    let draft_msg = head_message(root, "HEAD");
    assert!(
        !draft_msg.contains("Arks-Change-Id"),
        "draft must omit trailer:\n{draft_msg}"
    );

    ok(
        root,
        &[
            "sandbox",
            "fork",
            "--count",
            "1",
            "--prefix",
            "sb",
            "--in-memory",
        ],
    );
    ok(
        root,
        &["sandbox", "write", "sb-00", "s.txt", "--content", "s\n"],
    );
    ok(
        root,
        &[
            "sandbox",
            "commit",
            "sb-00",
            "-m",
            "feat: sandbox no trailer",
        ],
    );
    ok(
        root,
        &["swarm", "integrate", "sb-00", "--onto", "main", "--linear"],
    );
    let main_msg = head_message(root, "main");
    assert!(
        main_msg.contains("sandbox no trailer"),
        "unexpected integrated head:\n{main_msg}"
    );
    assert!(
        !main_msg.contains("Arks-Change-Id"),
        "swarm integrate --linear must omit trailer on main:\n{main_msg}"
    );
}
