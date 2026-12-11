//! `arks lane commit` and `arks swarm integrate` keep what the user staged (#907).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.4 item 2 (User staging).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Stage Tester")
        .env("GIT_AUTHOR_EMAIL", "stage@example.com")
        .env("GIT_COMMITTER_NAME", "Stage Tester")
        .env("GIT_COMMITTER_EMAIL", "stage@example.com")
        .env("ARKS_ACTOR", "stage-tester")
        .env("ARKS_PERSONALITY", personality)
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("spawn arks")
}

fn ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).replace('\r', "")
}

fn arks(root: &Path, args: &[&str]) -> String {
    ok(&run(root, args, "arks"), &args.join(" "))
}

fn git(root: &Path, args: &[&str]) -> String {
    ok(&run(root, args, "git"), &args.join(" "))
}

fn numbered() -> String {
    (1..=30).map(|n| format!("{n}\n")).collect()
}

fn append(path: &Path, line: &str) {
    let mut text = fs::read_to_string(path).unwrap();
    text.push_str(line);
    text.push('\n');
    fs::write(path, text).unwrap();
}

/// A repository with lane `lb` leased on `pkg-b` and three staged changes in
/// `pkg-c` that no lane owns: a modification, a new file, and a deletion.
fn repo_with_user_staging() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    for d in ["pkg-b", "pkg-c"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    fs::write(root.join("pkg-b/y"), numbered()).unwrap();
    fs::write(root.join("pkg-c/z"), numbered()).unwrap();
    fs::write(root.join("pkg-c/gone"), "gone\n").unwrap();
    arks(&root, &["init", "-b", "main"]);
    arks(&root, &["add", "-A"]);
    arks(&root, &["commit", "-m", "init"]);
    arks(&root, &["kinetic", "enable"]);
    arks(&root, &["lane", "create", "lb"]);
    arks(
        &root,
        &[
            "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "b", "--ttl", "600",
        ],
    );

    append(&root.join("pkg-c/z"), "human");
    fs::write(root.join("pkg-c/new.txt"), "newfile\n").unwrap();
    git(&root, &["add", "pkg-c/z", "pkg-c/new.txt"]);
    git(&root, &["rm", "-q", "--cached", "pkg-c/gone"]);
    (dir, root)
}

const STAGED: &str = "D\tpkg-c/gone\nA\tpkg-c/new.txt\nM\tpkg-c/z\n";

fn staged(root: &Path) -> String {
    git(root, &["diff", "--cached", "--name-status"])
}

#[test]
fn lane_commit_keeps_staging_outside_the_lane() {
    let (_dir, root) = repo_with_user_staging();
    assert_eq!(staged(&root), STAGED);

    append(&root.join("pkg-b/y"), "b");
    arks(&root, &["lane", "commit", "lb", "-m", "lb one"]);

    assert_eq!(staged(&root), STAGED);
}

#[test]
fn integrate_keeps_staging_and_the_user_commit_holds_it() {
    let (_dir, root) = repo_with_user_staging();
    append(&root.join("pkg-b/y"), "b");
    arks(&root, &["lane", "commit", "lb", "-m", "lb one"]);

    arks(
        &root,
        &[
            "swarm",
            "integrate",
            "lane(lb)",
            "--onto",
            "main",
            "--linear",
        ],
    );

    assert_eq!(staged(&root), STAGED);
    git(&root, &["commit", "-q", "-m", "human: staged earlier"]);
    let names = git(
        &root,
        &["diff-tree", "--no-commit-id", "--name-status", "-r", "HEAD"],
    );
    assert_eq!(names, STAGED);
    assert_eq!(staged(&root), "");
}

#[test]
fn integrate_warns_when_it_changes_a_staged_path() {
    let (_dir, root) = repo_with_user_staging();
    // The user stages an early state of the lane's file; the lane then moves on.
    append(&root.join("pkg-b/y"), "b");
    git(&root, &["add", "pkg-b/y"]);
    let staged_blob = git(&root, &["rev-parse", ":pkg-b/y"]);
    append(&root.join("pkg-b/y"), "b2");
    arks(&root, &["lane", "commit", "lb", "-m", "lb two lines"]);

    let out = run(
        &root,
        &[
            "swarm",
            "integrate",
            "lane(lb)",
            "--onto",
            "main",
            "--linear",
        ],
        "arks",
    );
    ok(&out, "swarm integrate");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("pkg-b/y") && err.contains("staged"),
        "missing staged-overlap warning: {err}"
    );

    // The staged entry is kept as staged, not replaced by the integrated content.
    assert_eq!(git(&root, &["rev-parse", ":pkg-b/y"]), staged_blob);
    assert!(staged(&root).contains("M\tpkg-b/y\n"));
}

/// A staged entry the integration made stale is dropped (#996): `git mv` stages
/// the old content under the new name, the lane commits the rename with an
/// edit, and after the integration the work tree already has that content.
#[test]
fn integrate_drops_a_staged_rename_the_lane_committed() {
    let (_dir, root) = repo_with_user_staging();
    git(&root, &["mv", "pkg-b/y", "pkg-b/y2"]);
    append(&root.join("pkg-b/y2"), "more");
    arks(&root, &["lane", "commit", "lb", "-m", "lb rename"]);

    let out = run(
        &root,
        &[
            "swarm",
            "integrate",
            "lane(lb)",
            "--onto",
            "main",
            "--linear",
        ],
        "arks",
    );
    ok(&out, "swarm integrate");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("pkg-b/y2"), "unexpected warning: {err}");

    // The index follows the integrated rename; the user's own staging stays.
    assert_eq!(
        git(&root, &["rev-parse", ":pkg-b/y2"]),
        git(&root, &["rev-parse", "HEAD:pkg-b/y2"])
    );
    assert_eq!(staged(&root), STAGED);
    let status = git(&root, &["status", "--porcelain", "--", "pkg-b"]);
    assert_eq!(status, "", "{status}");
}
