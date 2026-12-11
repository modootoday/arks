//! End-to-end CLI tests: `arks draft` / `arks amend` refuse to snapshot a
//! working tree that holds the work of applied lanes (#993).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.13.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Draft Tester")
        .env("GIT_AUTHOR_EMAIL", "draft@example.com")
        .env("GIT_COMMITTER_NAME", "Draft Tester")
        .env("GIT_COMMITTER_EMAIL", "draft@example.com")
        .env("ARKS_ACTOR", "draft-tester")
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

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel))
        .unwrap()
        .replace("\r\n", "\n")
}

/// `main` with two files and two applied lanes, each with a lease on its package.
fn repo_with_two_lanes() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    for d in ["pkg-a", "pkg-b"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    ok(&run_arks(&root, &["init", "-b", "main"], "git"), "init");
    fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
    fs::write(root.join("pkg-b/y"), "1\n2\n3\n").unwrap();
    ok(
        &run_arks(&root, &["add", "pkg-a/x", "pkg-b/y"], "git"),
        "add",
    );
    ok(&run_arks(&root, &["commit", "-m", "init"], "git"), "commit");
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    for (lane, pkg, holder) in [("la", "pkg-a", "a"), ("lb", "pkg-b", "b")] {
        ok(
            &run_arks(&root, &["lane", "create", lane], "arks"),
            "lane create",
        );
        ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", pkg, "--lane", lane, "--holder", holder, "--ttl",
                    "600",
                ],
                "arks",
            ),
            "lease",
        );
    }
    (dir, root)
}

#[test]
fn draft_and_amend_refuse_while_applied_lanes_hold_work() {
    let (_dir, root) = repo_with_two_lanes();
    fs::write(root.join("pkg-a/x"), "1\n2\n3\na1\n").unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la one"], "arks"),
        "lane commit la",
    );
    fs::write(root.join("pkg-b/y"), "1\n2\n3\nb-wip\n").unwrap();
    let head_before = ok(&run_arks(&root, &["rev-parse", "HEAD"], "git"), "rev-parse");

    for verb in ["draft", "amend"] {
        let out = run_arks(&root, &[verb, "-m", "agent c"], "arks");
        assert!(!out.status.success(), "`{verb}` must refuse");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("refusing `arks {verb}`"))
                && stderr.contains("la (applied commits)")
                && stderr.contains("lb (1 uncommitted change(s))"),
            "{stderr}"
        );
    }

    assert_eq!(
        ok(
            &run_arks(&root, &["symbolic-ref", "HEAD"], "git"),
            "symbolic-ref"
        )
        .trim(),
        "refs/heads/main",
        "HEAD stays attached"
    );
    assert_eq!(
        ok(&run_arks(&root, &["rev-parse", "HEAD"], "git"), "rev-parse"),
        head_before
    );
    assert_eq!(read(&root, "pkg-b/y"), "1\n2\n3\nb-wip\n");
    // The holder of lb can still commit its own edit.
    ok(
        &run_arks(&root, &["lane", "commit", "lb", "-m", "lb one"], "arks"),
        "lane commit lb",
    );
}

#[test]
fn draft_works_when_applied_lanes_hold_nothing_or_are_unapplied() {
    let (_dir, root) = repo_with_two_lanes();

    // Applied lanes without commits or owned changes do not block.
    ok(
        &run_arks(&root, &["draft", "-m", "empty lanes"], "arks"),
        "draft with empty applied lanes",
    );
    ok(&run_arks(&root, &["switch", "main"], "git"), "switch main");

    // A lane with commits blocks until it is unapplied.
    fs::write(root.join("pkg-a/x"), "1\n2\n3\na1\n").unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la one"], "arks"),
        "lane commit la",
    );
    assert!(
        !run_arks(&root, &["draft", "-m", "blocked"], "arks")
            .status
            .success()
    );
    ok(
        &run_arks(&root, &["lane", "unapply", "la"], "arks"),
        "lane unapply",
    );
    ok(
        &run_arks(&root, &["draft", "-m", "after unapply"], "arks"),
        "draft after unapply",
    );
}
