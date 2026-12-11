//! End-to-end CLI tests for the `lane(<name>)` / `lanes()` revision spelling (#906, #953).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Lane Head Spelling).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Lane Tester")
        .env("GIT_AUTHOR_EMAIL", "lane@example.com")
        .env("GIT_COMMITTER_NAME", "Lane Tester")
        .env("GIT_COMMITTER_EMAIL", "lane@example.com")
        .env("ARKS_ACTOR", "lane-tester")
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

fn lane_commit(root: &Path, lane: &str, dir: &str, msg: &str) -> String {
    ok(&run_arks(root, &["lane", "create", lane]), "lane create");
    ok(
        &run_arks(
            root,
            &[
                "lease", "acquire", "--path", dir, "--lane", lane, "--holder", lane, "--ttl", "600",
            ],
        ),
        "lease",
    );
    fs::write(root.join(dir).join("x"), format!("1\n{msg}\n")).unwrap();
    ok(
        &run_arks(root, &["lane", "commit", lane, "-m", msg]),
        "lane commit",
    );
    let lanes: serde_json::Value =
        serde_json::from_str(&ok(&run_arks(root, &["lane", "list", "--json"]), "list")).unwrap();
    lanes
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == lane)
        .unwrap()["head_commit_oid"]
        .as_str()
        .unwrap()
        .to_string()
}

fn revset(root: &Path, expr: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(root, &["revset", expr, "--json"]),
        &format!("revset {expr}"),
    ))
    .unwrap();
    let mut oids: Vec<String> = v
        .as_array()
        .or_else(|| v["revisions"].as_array())
        .unwrap_or_else(|| panic!("unexpected revset json: {v}"))
        .iter()
        .map(|e| {
            e.as_str()
                .or_else(|| e["oid"].as_str())
                .or_else(|| e["commit_oid"].as_str())
                .unwrap_or_else(|| panic!("unexpected revset entry: {e}"))
                .to_string()
        })
        .collect();
    oids.sort();
    oids
}

#[test]
fn issue_906_lane_head_has_a_revision_spelling() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    for d in ["pkg-a", "pkg-b"] {
        fs::create_dir_all(root.join(d)).unwrap();
        fs::write(root.join(d).join("x"), "1\n").unwrap();
    }
    ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    ok(&run_arks(&root, &["add", "-A"]), "add");
    ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
    let la = lane_commit(&root, "la", "pkg-a", "one-a");
    let lb = lane_commit(&root, "lb", "pkg-b", "one-b");

    assert_eq!(revset(&root, "lane(la)"), vec![la.clone()]);
    assert_eq!(revset(&root, "lane(\"lb\")"), vec![lb.clone()]);
    let mut both = vec![la.clone(), lb.clone()];
    both.sort();
    assert_eq!(revset(&root, "lanes()"), both);
    // Composes with other operators: the lane commit's parent is the init commit.
    assert_eq!(revset(&root, "lane(la)-").len(), 1);

    // An unknown lane is an error that names the lane.
    let missing = run_arks(&root, &["revset", "lane(nope)"]);
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("lane(nope)"),
        "stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );

    // Accepted where a single revision is expected.
    let from: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(
            &root,
            &[
                "lane",
                "create",
                "lc",
                "--from",
                "lane(la)",
                "--no-apply",
                "--json",
            ],
        ),
        "lane create --from lane(la)",
    ))
    .unwrap();
    assert_eq!(from["base_commit_oid"], la.as_str());

    let spawned: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(
            &root,
            &["ws", "spawn", "v1", "--from", "lane(la)", "--json"],
        ),
        "ws spawn --from lane(la)",
    ))
    .unwrap();
    assert!(
        spawned.to_string().contains(&la),
        "workspace not based on lane head: {spawned}"
    );

    let sl = ok(
        &run_arks(&root, &["sl", "-r", "lane(la)"]),
        "sl -r lane(la)",
    );
    assert!(sl.contains("one-a") && !sl.contains("one-b"), "sl: {sl}");

    ok(
        &run_arks(
            &root,
            &[
                "sandbox",
                "fork",
                "--count",
                "1",
                "--from",
                "lane(la)",
                "--in-memory",
                "--prefix",
                "sbx",
            ],
        ),
        "sandbox fork --from lane(la)",
    );

    // Accepted by `swarm integrate`: only lane `la` lands.
    ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                "lane(la)",
                "--onto",
                "main",
                "--linear",
            ],
        ),
        "swarm integrate lane(la)",
    );
    let log = ok(&run_arks(&root, &["log", "--format=%s", "main"]), "log");
    assert_eq!(log.lines().collect::<Vec<_>>(), vec!["one-a", "init"]);
}

const AMBIGUOUS_TAIL: &str = "unknown revision or path not in the working tree.\n\
     Use '--' to separate paths from revisions, like this:\n\
     'git <command> [<revision>...] -- [<file>...]'";

fn init_repo(root: &Path) {
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::write(root.join("pkg-a").join("x"), "1\n").unwrap();
    ok(&run_arks(root, &["init", "-b", "main"]), "init");
    ok(&run_arks(root, &["add", "-A"]), "add");
    ok(&run_arks(root, &["commit", "-m", "init"]), "commit");
}

/// Exit code and stderr (CRLF-normalised, trimmed) of a failing invocation.
fn failure(root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = run_arks(root, args);
    assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n");
    (out.status.code(), stderr.trim().to_string())
}

/// The four Git-shaped verbs keep their stock error for `spelling`.
fn assert_stock_errors(root: &Path, spelling: &str) {
    for verb in ["show", "log"] {
        assert_eq!(
            failure(root, &[verb, spelling]),
            (Some(1), format!("error: unknown revision: {spelling}")),
            "{verb} {spelling}"
        );
    }
    let ambiguous = format!("fatal: ambiguous argument '{spelling}': {AMBIGUOUS_TAIL}");
    assert_eq!(
        failure(root, &["diff", "main", spelling]),
        (Some(128), ambiguous.clone()),
        "diff main {spelling}"
    );
    let out = run_arks(root, &["rev-parse", spelling]);
    assert_eq!(out.status.code(), Some(128), "rev-parse {spelling}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        spelling,
        "rev-parse echoes the unresolved argument"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr)
            .replace("\r\n", "\n")
            .trim(),
        ambiguous,
        "rev-parse {spelling}"
    );
}

#[test]
fn issue_953_git_shaped_verbs_resolve_lane_head() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    init_repo(&root);
    ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
    let init = ok(&run_arks(&root, &["rev-parse", "main"]), "rev-parse main");
    let la = lane_commit(&root, "la", "pkg-a", "one-a");

    let rev_parse = ok(&run_arks(&root, &["rev-parse", "lane(la)"]), "rev-parse");
    assert_eq!(rev_parse.trim(), la);
    let lane_ref = ok(
        &run_arks(&root, &["rev-parse", "refs/arks/lanes/la"]),
        "rev-parse lane ref",
    );
    assert_eq!(lane_ref.trim(), la);
    // Git suffix operators apply to the resolved lane head.
    let parent = ok(&run_arks(&root, &["rev-parse", "lane(la)~1"]), "lane(la)~1");
    assert_eq!(parent.trim(), init.trim());

    let show = ok(
        &run_arks(&root, &["show", "lane(la)", "--no-patch", "--format=%H %s"]),
        "show lane(la)",
    );
    assert_eq!(show.trim(), format!("{la} one-a"));

    let log = ok(
        &run_arks(&root, &["log", "lane(la)", "--format=%s"]),
        "log lane(la)",
    );
    assert_eq!(log.lines().collect::<Vec<_>>(), vec!["one-a", "init"]);
    let range = ok(
        &run_arks(&root, &["log", "main..lane(la)", "--format=%s"]),
        "log main..lane(la)",
    );
    assert_eq!(range.lines().collect::<Vec<_>>(), vec!["one-a"]);

    let diff = ok(
        &run_arks(&root, &["diff", "main", "lane(la)", "--name-only"]),
        "diff main lane(la)",
    );
    assert_eq!(diff.trim(), "pkg-a/x");

    // An unknown lane keeps each verb's stock error.
    assert_stock_errors(&root, "lane(nope)");
    // `lanes()` is a set, not a single revision: revset-only.
    assert_stock_errors(&root, "lanes()");

    // A path with that literal name wins, as it does for stock Git path arguments.
    fs::write(root.join("lane(la)"), "file\n").unwrap();
    let as_path = ok(&run_arks(&root, &["rev-parse", "lane(la)"]), "path wins");
    assert_eq!(as_path.trim(), "lane(la)");
    let diff_path = ok(
        &run_arks(&root, &["diff", "main", "lane(la)", "--name-only"]),
        "diff main -- path",
    );
    assert_eq!(diff_path.trim(), "", "argument read as a pathspec");
    fs::remove_file(root.join("lane(la)")).unwrap();

    // A real ref with that literal name wins over the lane spelling.
    ok(
        &run_arks(&root, &["update-ref", "refs/heads/lane(la)", init.trim()]),
        "update-ref",
    );
    let as_ref = ok(&run_arks(&root, &["rev-parse", "lane(la)"]), "ref wins");
    assert_eq!(as_ref.trim(), init.trim());
}

#[test]
fn issue_953_classic_repo_keeps_stock_errors_for_lane_spelling() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    init_repo(&root);
    assert_stock_errors(&root, "lane(la)");
}
