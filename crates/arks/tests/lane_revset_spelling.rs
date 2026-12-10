//! End-to-end CLI tests for the `lane(<name>)` / `lanes()` revision spelling (#906).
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
