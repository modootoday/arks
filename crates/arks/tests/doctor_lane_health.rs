//! End-to-end CLI tests: `arks doctor` reports broken lane state (#998).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (`arks doctor` per-lane findings).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Doctor Tester")
        .env("GIT_AUTHOR_EMAIL", "doctor@example.com")
        .env("GIT_COMMITTER_NAME", "Doctor Tester")
        .env("GIT_COMMITTER_EMAIL", "doctor@example.com")
        .env("ARKS_ACTOR", "doctor-tester")
        .env("ARKS_PERSONALITY", "arks")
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

fn repo_with_committed_lane() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
    ok(&run_arks(&root, &["add", "pkg-a/x"]), "add");
    ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
    ok(&run_arks(&root, &["lane", "create", "la"]), "lane create");
    ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
        ),
        "lease",
    );
    fs::write(root.join("pkg-a/x"), "1\n2\n3\na1\n").unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la one"]),
        "lane commit",
    );
    (dir, root)
}

fn doctor_warnings(root: &Path) -> Vec<String> {
    let raw = ok(&run_arks(root, &["doctor", "--json"]), "doctor --json");
    let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
    json["repository"]["kinetic"]["warnings"]
        .as_array()
        .expect("warnings array")
        .iter()
        .map(|w| w.as_str().unwrap().to_string())
        .collect()
}

fn op_count(root: &Path) -> usize {
    ok(&run_arks(root, &["op", "log", "-n", "1000"]), "op log")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count()
}

#[test]
fn doctor_is_quiet_for_healthy_lanes() {
    let (_dir, root) = repo_with_committed_lane();
    let lane_warnings: Vec<String> = doctor_warnings(&root)
        .into_iter()
        .filter(|w| w.starts_with("lane "))
        .collect();
    assert!(lane_warnings.is_empty(), "{lane_warnings:?}");
}

#[test]
fn doctor_reports_a_missing_lane_ref_without_touching_the_journal() {
    let (_dir, root) = repo_with_committed_lane();
    ok(
        &run_arks(&root, &["update-ref", "-d", "refs/arks/lanes/la"]),
        "delete lane ref",
    );
    let ops = op_count(&root);

    let warnings = doctor_warnings(&root);
    assert!(
        warnings.iter().any(|w| w.contains("lane `la`")
            && w.contains("is missing")
            && w.contains("arks lane repair la")),
        "{warnings:?}"
    );
    let text = ok(&run_arks(&root, &["doctor"]), "doctor");
    assert!(
        text.contains("warning:") && text.contains("arks lane repair la"),
        "{text}"
    );
    assert_eq!(op_count(&root), ops, "doctor must not record an operation");
}

#[test]
fn doctor_reports_lane_content_missing_from_the_working_tree() {
    let (_dir, root) = repo_with_committed_lane();
    // As after `git checkout -- pkg-a/x`: the path is back at its HEAD content.
    ok(
        &run_arks(&root, &["checkout", "--", "pkg-a/x"]),
        "checkout path",
    );

    let warnings = doctor_warnings(&root);
    assert!(
        warnings.iter().any(|w| w.contains("lane `la`")
            && w.contains("missing from the working tree")
            && w.contains("pkg-a/x")),
        "{warnings:?}"
    );
}
