//! End-to-end CLI tests: `arks sandbox promote` keeps uncommitted work and
//! applied lane content that the promoted commit does not touch (#995).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md`
//! ("Promote keeps local work").

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Promote Tester")
        .env("GIT_AUTHOR_EMAIL", "promote@example.com")
        .env("GIT_COMMITTER_NAME", "Promote Tester")
        .env("GIT_COMMITTER_EMAIL", "promote@example.com")
        .env("ARKS_ACTOR", "promote-tester")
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

fn subject(root: &Path, rev: &str) -> String {
    ok(
        &run_arks(root, &["log", "--format=%s", "-1", rev], "git"),
        "log",
    )
    .trim()
    .to_string()
}

/// `main` with three files, lane `la` holding a committed line in `pkg-a/x`,
/// and an uncommitted edit of lane `lb` in `pkg-b/y`.
fn repo_with_lane_work() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    for d in ["pkg-a", "pkg-b", "pkg-c"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    ok(&run_arks(&root, &["init", "-b", "main"], "git"), "init");
    fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
    fs::write(root.join("pkg-b/y"), "1\n2\n3\n").unwrap();
    fs::write(root.join("pkg-c/z"), "c\n").unwrap();
    ok(
        &run_arks(&root, &["add", "pkg-a/x", "pkg-b/y", "pkg-c/z"], "git"),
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
    fs::write(root.join("pkg-a/x"), "1\n2\n3\na1\n").unwrap();
    ok(
        &run_arks(&root, &["lane", "commit", "la", "-m", "la one"], "arks"),
        "lane commit",
    );
    fs::write(root.join("pkg-b/y"), "1\n2\n3\nb-wip\n").unwrap();
    (dir, root)
}

fn sandbox_commit(root: &Path, prefix: &str, content: &str) -> String {
    let id = format!("{prefix}-00");
    ok(
        &run_arks(
            root,
            &[
                "sandbox", "fork", "--count", "1", "--prefix", prefix, "--cow",
            ],
            "arks",
        ),
        "sandbox fork",
    );
    ok(
        &run_arks(
            root,
            &["sandbox", "write", &id, "pkg-c/z", "--content", content],
            "arks",
        ),
        "sandbox write",
    );
    ok(
        &run_arks(
            root,
            &["sandbox", "commit", &id, "-m", "sandbox: z"],
            "arks",
        ),
        "sandbox commit",
    );
    id
}

#[test]
fn promote_keeps_other_lanes_work_in_the_working_tree() {
    let (_dir, root) = repo_with_lane_work();
    let id = sandbox_commit(&root, "sb", "from sandbox");

    ok(
        &run_arks(
            &root,
            &["sandbox", "promote", &id, "--onto", "main"],
            "arks",
        ),
        "sandbox promote",
    );

    assert_eq!(subject(&root, "main"), "sandbox: z");
    assert_eq!(read(&root, "pkg-c/z").trim_end(), "from sandbox");
    assert_eq!(
        read(&root, "pkg-b/y"),
        "1\n2\n3\nb-wip\n",
        "the uncommitted edit of lane lb stays"
    );
    assert_eq!(
        read(&root, "pkg-a/x"),
        "1\n2\n3\na1\n",
        "the applied content of lane la stays"
    );
    let status = ok(
        &run_arks(&root, &["lane", "status", "la"], "arks"),
        "lane status la",
    );
    assert!(
        status.contains("hunks=0"),
        "lane la has no pending removal of its own line:\n{status}"
    );
}

#[test]
fn promote_refuses_when_it_would_overwrite_a_local_edit() {
    let (_dir, root) = repo_with_lane_work();
    let id = sandbox_commit(&root, "sb", "from sandbox");
    fs::write(root.join("pkg-c/z"), "mine\n").unwrap();

    let out = run_arks(
        &root,
        &["sandbox", "promote", &id, "--onto", "main"],
        "arks",
    );
    assert!(!out.status.success(), "promote must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("would be overwritten by sandbox promote") && stderr.contains("pkg-c/z"),
        "{stderr}"
    );
    assert_eq!(read(&root, "pkg-c/z"), "mine\n", "the local edit stays");
    assert_eq!(subject(&root, "main"), "init", "main did not move");
    assert_eq!(read(&root, "pkg-b/y"), "1\n2\n3\nb-wip\n");
}
