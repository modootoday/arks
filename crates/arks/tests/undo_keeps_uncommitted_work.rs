//! End-to-end CLI tests: `arks undo` writes only what the undone operation
//! changed. Other lanes' uncommitted edits, the user's staged entries and the
//! applied content of the integrated lane stay (#975, #991), and an edit that
//! the undo would overwrite stops it before anything is changed.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Safe undo).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Undo Tester")
        .env("GIT_AUTHOR_EMAIL", "undo@example.com")
        .env("GIT_COMMITTER_NAME", "Undo Tester")
        .env("GIT_COMMITTER_EMAIL", "undo@example.com")
        .env("ARKS_ACTOR", "undo-tester")
        .env("ARKS_PERSONALITY", personality)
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn body(extra: &[&str]) -> String {
    let mut s: String = (1..=30).map(|n| format!("{n}\n")).collect();
    for e in extra {
        s.push_str(e);
        s.push('\n');
    }
    s
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel))
        .unwrap()
        .replace("\r\n", "\n")
}

fn subjects(root: &Path) -> Vec<String> {
    ok(
        &run_arks(root, &["log", "--format=%s", "main"], "arks"),
        "log",
    )
    .lines()
    .map(str::to_string)
    .collect()
}

fn rev(root: &Path, name: &str) -> String {
    ok(&run_arks(root, &["rev-parse", name], "arks"), "rev-parse")
        .trim()
        .to_string()
}

/// Two lanes with leases on `pkg-a` / `pkg-b`; lane `la` has one commit.
fn repo_with_committed_lane() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::create_dir_all(root.join("pkg-b")).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"], "arks"), "init");
    fs::write(root.join("pkg-a/x"), body(&[])).unwrap();
    fs::write(root.join("pkg-b/y"), body(&[])).unwrap();
    ok(
        &run_arks(&root, &["add", "pkg-a/x", "pkg-b/y"], "arks"),
        "add",
    );
    ok(
        &run_arks(&root, &["commit", "-m", "init"], "arks"),
        "commit",
    );
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    for (lane, pkg) in [("la", "pkg-a"), ("lb", "pkg-b")] {
        ok(
            &run_arks(&root, &["lane", "create", lane], "arks"),
            "lane create",
        );
        ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", pkg, "--lane", lane, "--holder", lane, "--ttl",
                    "600",
                ],
                "arks",
            ),
            "lease",
        );
    }
    fs::write(root.join("pkg-a/x"), body(&["a1"])).unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la one"], "arks"),
        "lane commit",
    );
    (dir, root)
}

fn integrate_la(root: &Path) {
    let tip = rev(root, "refs/arks/lanes/la");
    ok(
        &run_arks(
            root,
            &["swarm", "integrate", &tip, "--onto", "main", "--linear"],
            "arks",
        ),
        "swarm integrate",
    );
}

#[test]
fn undo_of_integrate_keeps_other_lanes_edits_staging_and_lane_content() {
    let (_dir, root) = repo_with_committed_lane();
    // Lane `lb`: an uncommitted edit. The user: a staged new file.
    fs::write(root.join("pkg-b/y"), body(&["b-wip"])).unwrap();
    fs::write(root.join("s.txt"), "s\n").unwrap();
    ok(&run_arks(&root, &["add", "s.txt"], "git"), "git add");

    integrate_la(&root);
    assert_eq!(subjects(&root), ["la one", "init"]);

    ok(&run_arks(&root, &["undo"], "arks"), "undo");
    assert_eq!(subjects(&root), ["init"], "the branch is back");

    assert_eq!(
        read(&root, "pkg-b/y"),
        body(&["b-wip"]),
        "lb's uncommitted edit stays"
    );
    assert_eq!(
        read(&root, "pkg-a/x"),
        body(&["a1"]),
        "la's committed content stays applied"
    );
    let status = ok(
        &run_arks(&root, &["status", "--porcelain"], "git"),
        "status",
    );
    assert!(
        status.lines().any(|l| l == "A  s.txt"),
        "the staged file stays staged:\n{status}"
    );

    // The lane still holds its commit and reports no pending change of its own.
    let lane = ok(
        &run_arks(&root, &["lane", "status", "la"], "arks"),
        "lane status",
    );
    assert!(lane.contains("hunks=0"), "{lane}");
    assert!(!lane.contains("missing from the working tree"), "{lane}");
}

#[test]
fn redo_reapplies_an_undone_integrate() {
    let (_dir, root) = repo_with_committed_lane();
    integrate_la(&root);
    ok(&run_arks(&root, &["undo"], "arks"), "undo");
    assert_eq!(subjects(&root), ["init"]);

    ok(&run_arks(&root, &["redo"], "arks"), "redo");
    assert_eq!(subjects(&root), ["la one", "init"]);
    assert_eq!(read(&root, "pkg-a/x"), body(&["a1"]));
}

#[test]
fn undo_refuses_to_overwrite_an_edit_in_a_path_it_would_change() {
    let (_dir, root) = repo_with_committed_lane();
    fs::write(root.join("f.txt"), "one\n").unwrap();
    ok(&run_arks(&root, &["add", "f.txt"], "arks"), "add");
    ok(
        &run_arks(&root, &["commit", "-m", "add f", "f.txt"], "arks"),
        "commit",
    );
    // Undoing the commit removes `f.txt`; the edit below would be lost with it.
    fs::write(root.join("f.txt"), "one\nlocal edit\n").unwrap();

    let out = run_arks(&root, &["undo"], "arks");
    assert!(!out.status.success(), "undo must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("f.txt"), "{stderr}");
    assert!(stderr.contains("would be overwritten by undo"), "{stderr}");
    assert_eq!(read(&root, "f.txt"), "one\nlocal edit\n");
    assert_eq!(subjects(&root), ["add f", "init"], "nothing moved");
}

#[test]
fn undo_of_a_lane_commit_keeps_another_lanes_uncommitted_edit() {
    let (_dir, root) = repo_with_committed_lane();
    fs::write(root.join("pkg-b/y"), body(&["b-wip"])).unwrap();
    fs::write(root.join("pkg-a/x"), body(&["a1", "a2"])).unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la two"], "arks"),
        "lane commit",
    );
    // An edit made after the commit that is about to be undone.
    fs::write(root.join("pkg-b/y"), body(&["b-wip", "b-later"])).unwrap();

    ok(&run_arks(&root, &["undo"], "arks"), "undo");
    assert_eq!(
        read(&root, "pkg-b/y"),
        body(&["b-wip", "b-later"]),
        "lb's uncommitted edits stay"
    );
    assert_eq!(
        read(&root, "pkg-a/x"),
        body(&["a1", "a2"]),
        "la's edit is back as an uncommitted change"
    );
}

#[test]
fn redo_after_undo_of_a_lane_commit_restores_the_lane() {
    let (_dir, root) = repo_with_committed_lane();
    let tip = rev(&root, "refs/arks/lanes/la");

    ok(&run_arks(&root, &["undo"], "arks"), "undo");
    assert_eq!(read(&root, "pkg-a/x"), body(&["a1"]));

    ok(&run_arks(&root, &["redo"], "arks"), "redo");
    assert_eq!(
        rev(&root, "refs/arks/lanes/la"),
        tip,
        "the lane ref is back"
    );
    assert_eq!(
        read(&root, "pkg-a/x"),
        body(&["a1"]),
        "the lane content stays applied"
    );
}
