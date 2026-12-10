//! End-to-end CLI test: a `pre-commit` hook that rewrites and re-stages a lane file
//! during `arks lane commit` (#900).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Re-staged hook content).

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

fn numbered(extra: &[&str]) -> String {
    let mut s: String = (1..=40).map(|n| format!("{n}\n")).collect();
    for e in extra {
        s.push_str(e);
        s.push('\n');
    }
    s
}

fn write_hook(root: &Path, body: &str) {
    let path = root.join(".husky/_/pre-commit");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn issue_900_pre_commit_hook_restaged_edits_follow_the_lane() {
    // The hook stages through stock Git, as formatter hooks do.
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skipping: stock git is not available for the hook");
        return;
    }
    restaged_edits_follow_the_lane("git");
}

/// The same hook staging through `arks`, which reads the hook `GIT_INDEX_FILE` (#928).
#[test]
fn issue_928_pre_commit_hook_staging_with_arks_uses_the_hook_index() {
    let arks = env!("CARGO_BIN_EXE_arks").replace('\\', "/");
    restaged_edits_follow_the_lane(&format!("ARKS_PERSONALITY=git \"{arks}\""));
}

fn restaged_edits_follow_the_lane(git: &str) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    for d in ["pkg-a", "pkg-b"] {
        fs::create_dir_all(root.join(d)).unwrap();
        fs::write(root.join(d).join("x"), numbered(&[])).unwrap();
    }
    ok(&run_arks(&root, &["init", "-b", "main"], "arks"), "init");
    ok(&run_arks(&root, &["add", "-A"], "arks"), "add");
    ok(
        &run_arks(&root, &["commit", "-m", "init"], "arks"),
        "commit",
    );
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");

    // A formatter-style hook: append to every staged file and stage it again.
    write_hook(
        &root,
        &[
            "#!/bin/sh".to_string(),
            "set -e".to_string(),
            format!("for f in $({git} diff --cached --name-only); do"),
            "  echo formatted >> \"$f\"".to_string(),
            format!("  {git} add \"$f\""),
            "done".to_string(),
            String::new(),
        ]
        .join("\n"),
    );

    ok(
        &run_arks(&root, &["config", "core.hooksPath", ".husky/_"], "arks"),
        "set core.hooksPath",
    );
    ok(
        &run_arks(&root, &["lane", "create", "la"], "arks"),
        "lane la",
    );
    ok(
        &run_arks(&root, &["lane", "create", "lb"], "arks"),
        "lane lb",
    );
    for (dir, lane) in [("pkg-a", "la"), ("pkg-b", "lb")] {
        ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", dir, "--lane", lane, "--holder", lane, "--ttl",
                    "600",
                ],
                "arks",
            ),
            "lease",
        );
    }
    fs::write(root.join("pkg-a/x"), numbered(&["a2"])).unwrap();
    fs::write(root.join("pkg-b/x"), numbered(&["b2"])).unwrap();

    let out: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "fmt", "--json"],
            "arks",
        ),
        "lane commit with re-staging hook",
    ))
    .unwrap();
    let commit = out["commit_oid"].as_str().unwrap().to_string();

    // The commit holds the hook's content for the lane's file and nothing else.
    let committed = ok(
        &run_arks(&root, &["show", &format!("{commit}:pkg-a/x")], "git"),
        "show committed file",
    );
    assert_eq!(committed.replace('\r', ""), numbered(&["a2", "formatted"]));
    let names = ok(
        &run_arks(
            &root,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", &commit],
            "git",
        ),
        "diff-tree",
    );
    assert_eq!(names.lines().collect::<Vec<_>>(), vec!["pkg-a/x"]);

    // The other lane's pending edit is untouched and nothing is left over for `la`.
    assert_eq!(
        fs::read_to_string(root.join("pkg-b/x"))
            .unwrap()
            .replace('\r', ""),
        numbered(&["b2"])
    );
    let status: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(&root, &["lane", "status", "la", "--json"], "arks"),
        "lane status",
    ))
    .unwrap();
    assert_eq!(status["lanes"][0]["pending_hunks"], 0, "status: {status}");
}

/// Repo with `pkg-a/x` and `pkg-b/x`, Kinetic enabled, `core.hooksPath` set, lanes
/// `la` (leased on `pkg-a`) and `lb` (leased on `pkg-b`), and a pending edit to
/// `pkg-a/x`.
fn two_leased_lanes_with_hook(hook: &str) -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    for d in ["pkg-a", "pkg-b"] {
        fs::create_dir_all(root.join(d)).unwrap();
        fs::write(root.join(d).join("x"), numbered(&[])).unwrap();
    }
    ok(&run_arks(&root, &["init", "-b", "main"], "arks"), "init");
    ok(&run_arks(&root, &["add", "-A"], "arks"), "add");
    ok(
        &run_arks(&root, &["commit", "-m", "init"], "arks"),
        "commit",
    );
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    write_hook(&root, hook);
    ok(
        &run_arks(&root, &["config", "core.hooksPath", ".husky/_"], "arks"),
        "set core.hooksPath",
    );
    for (dir, lane) in [("pkg-a", "la"), ("pkg-b", "lb")] {
        ok(
            &run_arks(&root, &["lane", "create", lane], "arks"),
            "lane create",
        );
        ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", dir, "--lane", lane, "--holder", lane, "--ttl",
                    "600",
                ],
                "arks",
            ),
            "lease",
        );
    }
    fs::write(root.join("pkg-a/x"), numbered(&["a2"])).unwrap();
    (dir, root)
}

/// A hook that creates a file and stages it through `arks` (hook `GIT_INDEX_FILE`).
fn generating_hook(path: &str) -> String {
    let arks = env!("CARGO_BIN_EXE_arks").replace('\\', "/");
    [
        "#!/bin/sh".to_string(),
        "set -e".to_string(),
        format!("echo generated > {path}"),
        format!("ARKS_PERSONALITY=git \"{arks}\" add {path}"),
        String::new(),
    ]
    .join("\n")
}

#[test]
fn issue_954_new_file_staged_by_the_hook_joins_the_lane_commit() {
    let (_dir, root) = two_leased_lanes_with_hook(&generating_hook("pkg-a/gen.txt"));

    let out: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "gen", "--json"],
            "arks",
        ),
        "lane commit with generating hook",
    ))
    .unwrap();
    let commit = out["commit_oid"].as_str().unwrap().to_string();
    let names = ok(
        &run_arks(
            &root,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", &commit],
            "git",
        ),
        "diff-tree",
    );
    assert_eq!(
        names.lines().collect::<Vec<_>>(),
        vec!["pkg-a/gen.txt", "pkg-a/x"]
    );
    let generated = ok(
        &run_arks(&root, &["show", &format!("{commit}:pkg-a/gen.txt")], "git"),
        "show generated file",
    );
    assert_eq!(generated.replace('\r', ""), "generated\n");

    let status: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(&root, &["lane", "status", "la", "--json"], "arks"),
        "lane status",
    ))
    .unwrap();
    assert_eq!(status["lanes"][0]["pending_files"], 0, "status: {status}");
    assert!(
        !status["unassigned_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "pkg-a/gen.txt"),
        "generated file is not left unassigned: {status}"
    );

    // The hook stages the same file again on the next commit; it is not new any more.
    fs::write(root.join("pkg-a/x"), numbered(&["a2", "a3"])).unwrap();
    let out: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "again", "--json"],
            "arks",
        ),
        "second lane commit",
    ))
    .unwrap();
    let names = ok(
        &run_arks(
            &root,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                out["commit_oid"].as_str().unwrap(),
            ],
            "git",
        ),
        "diff-tree",
    );
    assert_eq!(names.lines().collect::<Vec<_>>(), vec!["pkg-a/x"]);
}

#[test]
fn issue_954_new_file_under_another_lanes_lease_fails_the_commit() {
    let (_dir, root) = two_leased_lanes_with_hook(&generating_hook("pkg-b/gen.txt"));

    let out = run_arks(&root, &["lane", "commit", "la", "-m", "gen"], "arks");
    assert!(!out.status.success(), "commit must refuse");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("pre-commit hook staged new file `pkg-b/gen.txt`") && err.contains("lb"),
        "refusal names the path and the holder: {err}"
    );
    let lanes: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(&root, &["lane", "list", "--json"], "arks"),
        "lane list",
    ))
    .unwrap();
    let la = lanes
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "la")
        .unwrap();
    assert_eq!(la["head_commit_oid"], la["base_commit_oid"], "no commit");
}
