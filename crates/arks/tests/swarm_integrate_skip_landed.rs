//! End-to-end CLI test: `arks swarm integrate --linear` skips a commit whose change
//! already reached the target as a replayed copy (#905).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.5.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Lane Tester")
        .env("GIT_AUTHOR_EMAIL", "lane@example.com")
        .env("GIT_COMMITTER_NAME", "Lane Tester")
        .env("GIT_COMMITTER_EMAIL", "lane@example.com")
        .env("ARKS_ACTOR", "lane-tester")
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

fn git(root: &Path, args: &[&str]) -> String {
    ok(&run_arks(root, args, "git"), &args.join(" "))
        .trim()
        .to_string()
}

fn lane_head(root: &Path) -> String {
    let lanes: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(root, &["lane", "list", "--json"], "arks"),
        "lane list",
    ))
    .unwrap();
    lanes[0]["head_commit_oid"].as_str().unwrap().to_string()
}

fn integrate(root: &Path) -> serde_json::Value {
    let head = lane_head(root);
    serde_json::from_str(&ok(
        &run_arks(
            root,
            &[
                "swarm",
                "integrate",
                &head,
                "--onto",
                "main",
                "--linear",
                "--json",
            ],
            "arks",
        ),
        "swarm integrate",
    ))
    .unwrap()
}

#[test]
fn issue_905_integrate_skips_change_already_landed_as_a_replayed_copy() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    for d in ["pkg-a", "pkg-c"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
    fs::write(root.join("pkg-c/z"), "1\n").unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"], "arks"), "init");
    ok(&run_arks(&root, &["add", "-A"], "arks"), "add");
    ok(
        &run_arks(&root, &["commit", "-m", "init"], "arks"),
        "commit",
    );
    let init = git(&root, &["rev-parse", "HEAD"]);
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    ok(&run_arks(&root, &["lane", "create", "la"], "arks"), "lane");
    ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            "arks",
        ),
        "lease",
    );
    fs::write(root.join("pkg-a/x"), "1\n2\n3\na2\n").unwrap();
    ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat(a): one"],
            "arks",
        ),
        "lane commit one",
    );
    integrate(&root);
    let landed = git(&root, &["rev-parse", "main"]);

    // A lander replays the commit onto a newer upstream tip: `main` becomes
    // init <- "peer: c" <- copy of "feat(a): one" (same change, different object ID).
    git(&root, &["reset", "--hard", &init]);
    fs::write(root.join("pkg-c/z"), "1\nup\n").unwrap();
    git(&root, &["commit", "-am", "peer: c"]);
    git(&root, &["cherry-pick", &landed]);
    let replayed = git(&root, &["rev-parse", "main"]);
    assert_ne!(replayed, landed);

    // The lane keeps working and is integrated again.
    fs::write(root.join("pkg-a/new.txt"), "n\n").unwrap();
    ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "--all", "-m", "feat(a): two"],
            "arks",
        ),
        "lane commit two",
    );
    let out = integrate(&root);

    assert_eq!(out["integrated_count"], 1, "integrate output: {out}");
    assert!(
        out["skipped"]
            .as_array()
            .is_some_and(|s| s.iter().any(|e| e["commit_oid"] == landed.as_str()
                && e["reason"].as_str().unwrap_or("").contains("already in"))),
        "landed commit must be reported as skipped: {out}"
    );
    let log = git(&root, &["log", "--format=%s", "main"]);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        vec!["feat(a): two", "feat(a): one", "peer: c", "init"]
    );

    // The lane follows what landed, so it has nothing pending.
    let main = git(&root, &["rev-parse", "main"]);
    assert_eq!(lane_head(&root), main);
    assert!(git(&root, &["status", "--porcelain"]).is_empty());
}
