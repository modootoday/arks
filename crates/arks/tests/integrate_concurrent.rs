//! End-to-end CLI test: concurrent `arks swarm integrate` runs in one checkout
//! all land (#1018).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.7 item 2
//! (`arks swarm integrate` holds the per-worktree lock).

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn arks_cmd(cwd: &Path, args: &[&str], personality: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Swarm Tester")
        .env("GIT_AUTHOR_EMAIL", "swarm@example.com")
        .env("GIT_COMMITTER_NAME", "Swarm Tester")
        .env("GIT_COMMITTER_EMAIL", "swarm@example.com")
        .env("ARKS_ACTOR", "swarm-tester")
        .env("ARKS_PERSONALITY", personality);
    cmd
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

fn run(cwd: &Path, args: &[&str], personality: &str, ctx: &str) -> String {
    ok(
        &arks_cmd(cwd, args, personality)
            .output()
            .expect("spawn arks"),
        ctx,
    )
}

#[test]
fn concurrent_integrates_in_one_checkout_all_land() {
    const LANES: usize = 4;
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    for i in 1..=LANES {
        fs::create_dir_all(root.join(format!("p{i}"))).unwrap();
        fs::write(root.join(format!("p{i}/f")), "1\n2\n3\n").unwrap();
        run(&root, &["add", &format!("p{i}/f")], "git", "add");
    }
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["kinetic", "enable"], "arks", "enable");

    let mut heads = Vec::new();
    for i in 1..=LANES {
        let lane = format!("L{i}");
        run(&root, &["lane", "create", &lane], "arks", "lane create");
        run(
            &root,
            &[
                "lease",
                "acquire",
                "--path",
                &format!("p{i}"),
                "--lane",
                &lane,
                "--holder",
                &format!("h{i}"),
                "--ttl",
                "300",
            ],
            "arks",
            "lease",
        );
        fs::write(root.join(format!("p{i}/f")), format!("1\n2\n3\nu{i}\n")).unwrap();
        run(
            &root,
            &["lane", "commit", &lane, "-m", &format!("u{i}")],
            "arks",
            "lane commit",
        );
        heads.push(
            run(
                &root,
                &["rev-parse", &format!("refs/arks/lanes/{lane}")],
                "git",
                "rev-parse",
            )
            .trim()
            .to_string(),
        );
    }

    // Start every integrate before waiting for any of them.
    let children: Vec<_> = heads
        .iter()
        .map(|head| {
            arks_cmd(
                &root,
                &["swarm", "integrate", head, "--onto", "main", "--linear"],
                "arks",
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn integrate")
        })
        .collect();
    for (i, child) in children.into_iter().enumerate() {
        let out = child.wait_with_output().expect("wait integrate");
        ok(&out, &format!("integrate of L{}", i + 1));
    }

    let log = run(&root, &["log", "--format=%s", "main"], "git", "log");
    let mut subjects: Vec<&str> = log.lines().collect();
    subjects.sort_unstable();
    let mut want: Vec<String> = (1..=LANES).map(|i| format!("u{i}")).collect();
    want.push("init".to_string());
    want.sort_unstable();
    assert_eq!(subjects, want, "every lane commit is on main:\n{log}");

    for i in 1..=LANES {
        let body = fs::read_to_string(root.join(format!("p{i}/f")))
            .unwrap()
            .replace("\r\n", "\n");
        assert_eq!(
            body,
            format!("1\n2\n3\nu{i}\n"),
            "p{i}/f keeps its lane line"
        );
    }
    assert_eq!(
        run(&root, &["status", "--porcelain"], "git", "status").trim(),
        "",
        "the working tree is clean"
    );
}
