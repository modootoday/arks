//! End-to-end CLI tests for lane state left stale by stock Git commands (#908):
//! an owned new file removed before commit, and a deleted `refs/arks/lanes/<name>`.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.10.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Lane Tester")
        .env("GIT_AUTHOR_EMAIL", "lane@example.com")
        .env("GIT_COMMITTER_NAME", "Lane Tester")
        .env("GIT_COMMITTER_EMAIL", "lane@example.com")
        .env("ARKS_ACTOR", "lane-tester");
    if !envs.iter().any(|(k, _)| *k == "ARKS_PERSONALITY") {
        cmd.env("ARKS_PERSONALITY", "arks");
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

fn assert_ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const GIT: &[(&str, &str)] = &[("ARKS_PERSONALITY", "git")];
const LANE_REF: &str = "refs/arks/lanes/la";

fn json(root: &Path, args: &[&str]) -> serde_json::Value {
    serde_json::from_str(&assert_ok(&run_arks(root, args, &[]), &args.join(" "))).unwrap()
}

fn lane(root: &Path, name: &str) -> serde_json::Value {
    json(root, &["lane", "list", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("lane {name} missing"))
}

fn lane_head(root: &Path) -> String {
    lane(root, "la")["head_commit_oid"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The `la` entry of `arks lane status la --json`.
fn status_entry(root: &Path) -> serde_json::Value {
    json(root, &["lane", "status", "la", "--json"])["lanes"][0].clone()
}

/// Object ID `name` resolves to, or `None` when it does not exist.
fn resolve_ref(root: &Path, name: &str) -> Option<String> {
    let out = run_arks(root, &["rev-parse", "--verify", "-q", name], GIT);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn body(lines: usize, extra: &[&str]) -> String {
    let mut s: String = (1..=lines).map(|n| format!("{n}\n")).collect();
    for e in extra {
        s.push_str(e);
        s.push('\n');
    }
    s
}

/// Stderr plus stdout: with `--json` refusals are reported on stdout.
fn output_text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    )
}

/// Paths in the tree of `rev`.
fn tree_paths(root: &Path, rev: &str) -> Vec<String> {
    assert_ok(
        &run_arks(root, &["ls-tree", "-r", "--name-only", rev], GIT),
        "ls-tree",
    )
    .lines()
    .map(str::to_string)
    .collect()
}

/// Repo with one 40-line file, Kinetic enabled, and lane `la` leased on `pkg-a`.
fn repo_with_leased_lane() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    assert_ok(&run_arks(&root, &["init", "-b", "main"], &[]), "init");
    fs::write(root.join("pkg-a/x"), body(40, &[])).unwrap();
    assert_ok(&run_arks(&root, &["add", "-A"], &[]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "init"], &[]), "commit");
    assert_ok(&run_arks(&root, &["kinetic", "enable"], &[]), "enable");
    assert_ok(&run_arks(&root, &["lane", "create", "la"], &[]), "lane la");
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease",
    );
    (dir, root)
}

/// [`repo_with_leased_lane`] plus one lane commit appending `a2`.
fn repo_with_one_lane_commit() -> (TempDir, PathBuf) {
    let (dir, root) = repo_with_leased_lane();
    fs::write(root.join("pkg-a/x"), body(40, &["a2"])).unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "one"], &[]),
        "lane commit one",
    );
    (dir, root)
}

/// Lane `la` owns the new file `pkg-a/new.txt`, which is then removed from disk.
fn repo_with_vanished_new_file() -> (TempDir, PathBuf) {
    let (dir, root) = repo_with_leased_lane();
    fs::write(root.join("pkg-a/new.txt"), "new\n").unwrap();
    let entry = status_entry(&root);
    assert_eq!(
        entry["lane"]["owned_files"],
        serde_json::json!(["pkg-a/new.txt"])
    );
    assert_eq!(entry["pending_files"], 1);
    assert!(entry.get("vanished_files").is_none());
    fs::remove_file(root.join("pkg-a/new.txt")).unwrap();
    (dir, root)
}

#[test]
fn status_marks_vanished_new_file() {
    let (_dir, root) = repo_with_vanished_new_file();

    let entry = status_entry(&root);
    assert_eq!(
        entry["vanished_files"],
        serde_json::json!(["pkg-a/new.txt"])
    );
    assert_eq!(entry["pending_files"], 0);

    let text = assert_ok(&run_arks(&root, &["lane", "status", "la"], &[]), "status");
    assert!(
        text.contains("file  pkg-a/new.txt (missing; run: arks lane repair la)"),
        "{text}"
    );
    assert!(text.contains("files=0"), "{text}");
}

#[test]
fn commit_refuses_when_only_vanished_files_are_owned() {
    let (_dir, root) = repo_with_vanished_new_file();
    let head_before = lane_head(&root);

    for args in [
        &["lane", "commit", "la", "--all", "-m", "after clean"][..],
        &["lane", "commit", "la", "-m", "after clean"][..],
    ] {
        let out = run_arks(&root, args, &[]);
        assert!(!out.status.success(), "{}", output_text(&out));
        let text = output_text(&out);
        assert!(text.contains("nothing to commit"), "{text}");
        assert!(text.contains("pkg-a/new.txt"), "{text}");
    }

    assert_eq!(lane_head(&root), head_before);
    assert_eq!(resolve_ref(&root, LANE_REF), None);
}

#[test]
fn repair_drops_vanished_new_file() {
    let (_dir, root) = repo_with_vanished_new_file();

    let report = json(&root, &["lane", "repair", "la", "--json"]);
    assert_eq!(report["repaired_lanes"][0]["removed_clean_files"], 1);

    let entry = status_entry(&root);
    assert_eq!(entry["lane"]["owned_files"], serde_json::json!([]));
    assert!(entry.get("vanished_files").is_none());
}

#[test]
fn commit_skips_vanished_file_and_keeps_real_change() {
    let (_dir, root) = repo_with_vanished_new_file();
    fs::write(root.join("pkg-a/x"), body(40, &["a2"])).unwrap();

    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "real change"], &[]),
        "lane commit",
    );

    let head = lane_head(&root);
    assert_eq!(tree_paths(&root, &head), vec!["pkg-a/x".to_string()]);
    assert_eq!(resolve_ref(&root, LANE_REF), Some(head));
    assert_eq!(lane(&root, "la")["owned_files"], serde_json::json!([]));
}

#[test]
fn deleted_tracked_file_still_commits() {
    let (_dir, root) = repo_with_leased_lane();
    fs::write(root.join("pkg-a/keep"), "keep\n").unwrap();
    fs::remove_file(root.join("pkg-a/x")).unwrap();
    let head_before = lane_head(&root);

    let entry = status_entry(&root);
    assert!(entry.get("vanished_files").is_none(), "{entry}");
    assert_eq!(entry["pending_files"], 2);

    assert_ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "delete x"], &[]),
        "lane commit",
    );

    let head = lane_head(&root);
    assert_ne!(head, head_before);
    assert_eq!(tree_paths(&root, &head), vec!["pkg-a/keep".to_string()]);
}

#[test]
fn deleted_lane_ref_is_flagged() {
    let (_dir, root) = repo_with_one_lane_commit();
    assert!(lane(&root, "la").get("ref_missing").is_none());

    assert_ok(
        &run_arks(&root, &["update-ref", "-d", LANE_REF], GIT),
        "update-ref -d",
    );
    assert_eq!(resolve_ref(&root, LANE_REF), None);

    assert_eq!(lane(&root, "la")["ref_missing"], true);
    let list = assert_ok(&run_arks(&root, &["lane", "list"], &[]), "lane list");
    assert!(list.contains("[ref missing]"), "{list}");

    let warnings = status_entry(&root)["warnings"].to_string();
    assert!(
        warnings.contains("lane ref `refs/arks/lanes/la` is missing"),
        "{warnings}"
    );
    assert!(warnings.contains("arks lane repair la"), "{warnings}");

    let sl_json = assert_ok(&run_arks(&root, &["sl", "--json"], &[]), "sl --json");
    assert!(sl_json.contains("\"ref_missing\": true"), "{sl_json}");
    let sl = assert_ok(&run_arks(&root, &["sl"], &[]), "sl");
    assert!(sl.contains("[lane:la:ref-missing]"), "{sl}");
}

#[test]
fn repair_restores_deleted_lane_ref() {
    let (_dir, root) = repo_with_one_lane_commit();
    let head = lane_head(&root);
    assert_ok(
        &run_arks(&root, &["update-ref", "-d", LANE_REF], GIT),
        "update-ref -d",
    );

    let report = json(&root, &["lane", "repair", "la", "--json"]);
    assert_eq!(report["repaired_lanes"][0]["lane"], "la");
    assert_eq!(report["repaired_lanes"][0]["refs_restored"], 1);
    assert_eq!(resolve_ref(&root, LANE_REF), Some(head.clone()));

    assert!(lane(&root, "la").get("ref_missing").is_none());
    assert!(status_entry(&root).get("warnings").is_none());
    let sl = assert_ok(&run_arks(&root, &["sl"], &[]), "sl");
    assert!(!sl.contains("ref-missing"), "{sl}");

    // A second repair has nothing left to restore and does not move the ref.
    let again = json(&root, &["lane", "repair", "la", "--json"]);
    assert_eq!(again["repaired_lanes"][0]["refs_restored"], 0);
    assert_eq!(resolve_ref(&root, LANE_REF), Some(head));
}

#[test]
fn repair_text_reports_restored_ref() {
    let (_dir, root) = repo_with_one_lane_commit();
    assert_ok(
        &run_arks(&root, &["update-ref", "-d", LANE_REF], GIT),
        "update-ref -d",
    );

    // Without a lane name, repair covers every lane.
    let text = assert_ok(&run_arks(&root, &["lane", "repair"], &[]), "lane repair");
    assert!(text.contains("+refs=1"), "{text}");
    assert!(text.contains("restored refs/arks/lanes/la"), "{text}");
    assert!(resolve_ref(&root, LANE_REF).is_some());
}

#[test]
fn lane_without_commits_is_not_flagged() {
    let (_dir, root) = repo_with_leased_lane();
    assert_eq!(resolve_ref(&root, LANE_REF), None);

    assert!(lane(&root, "la").get("ref_missing").is_none());
    assert!(status_entry(&root).get("warnings").is_none());
    let report = json(&root, &["lane", "repair", "la", "--json"]);
    assert_eq!(report["repaired_lanes"][0]["refs_restored"], 0);
    assert_eq!(resolve_ref(&root, LANE_REF), None);
}
