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
    let global_cfg = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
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

#[test]
fn concurrent_swarm_integrate_across_sibling_worktrees_keeps_every_commit() {
    const WORKERS: usize = 4;
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    for i in 0..WORKERS {
        fs::write(root.join(format!("f{i}.txt")), format!("base {i}\n")).unwrap();
    }
    run(&root, &["add", "."], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["branch", "trunk", "main"], "git", "branch");
    run(&root, &["kinetic", "enable"], "arks", "enable");

    let mut worktrees = Vec::new();
    let mut revs = Vec::new();
    for i in 0..WORKERS {
        let wt = dir.path().join(format!("wt-{i}"));
        run(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                &format!("feat-{i}"),
                wt.to_str().unwrap(),
                "trunk",
            ],
            "git",
            "worktree add",
        );
        fs::write(wt.join(format!("f{i}.txt")), format!("base {i}\nwt-{i}\n")).unwrap();
        run(&wt, &["commit", "-am", &format!("wt-{i}")], "git", "commit");
        let rev = run(&wt, &["rev-parse", "HEAD"], "git", "rev-parse")
            .trim()
            .to_string();
        worktrees.push(wt);
        revs.push(rev);
    }

    let children: Vec<_> = worktrees
        .iter()
        .zip(revs.iter())
        .map(|(wt, rev)| {
            arks_cmd(
                wt,
                &["swarm", "integrate", rev, "--onto", "trunk", "--linear"],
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
        ok(&out, &format!("sibling worktree integrate {i}"));
    }

    let log = run(&root, &["log", "--format=%s", "trunk"], "git", "log");
    let mut subjects: Vec<&str> = log.lines().collect();
    subjects.sort_unstable();
    let mut want: Vec<String> = (0..WORKERS).map(|i| format!("wt-{i}")).collect();
    want.push("init".to_string());
    want.sort_unstable();
    assert_eq!(
        subjects, want,
        "every sibling worktree integrate landed:\n{log}"
    );
}

#[test]
fn swarm_integrate_accepts_lane_name_directly() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    fs::write(root.join("a.txt"), "base\n").unwrap();
    run(&root, &["add", "a.txt"], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["kinetic", "enable"], "arks", "enable");
    run(&root, &["lane", "create", "l1"], "arks", "lane create");
    fs::write(root.join("a.txt"), "base\nlane-line\n").unwrap();
    run(
        &root,
        &["lane", "assign", "a.txt", "--lane", "l1"],
        "arks",
        "assign",
    );
    run(
        &root,
        &["lane", "commit", "l1", "-m", "from-lane"],
        "arks",
        "lane commit",
    );

    run(
        &root,
        &["swarm", "integrate", "l1", "--onto", "main", "--linear"],
        "arks",
        "swarm integrate by lane name",
    );
    let log = run(&root, &["log", "--format=%s", "main"], "git", "log");
    assert!(
        log.lines().any(|l| l == "from-lane"),
        "lane commit landed:\n{log}"
    );
}

#[test]
fn concurrent_bookmark_create_allows_only_one_winner() {
    const WORKERS: usize = 6;
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    fs::write(root.join("f.txt"), "1\n").unwrap();
    run(&root, &["add", "f.txt"], "git", "add");
    run(&root, &["commit", "-m", "one"], "git", "commit");
    fs::write(root.join("f.txt"), "1\n2\n").unwrap();
    run(&root, &["commit", "-am", "two"], "git", "commit");
    run(&root, &["kinetic", "enable"], "arks", "enable");

    let children: Vec<_> = (0..WORKERS)
        .map(|i| {
            let rev = if i % 2 == 0 { "HEAD" } else { "HEAD~1" };
            arks_cmd(&root, &["bookmark", "create", "bsame", "-r", rev], "arks")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn bookmark create")
        })
        .collect();
    let mut successes = 0usize;
    let mut already_exists = 0usize;
    for child in children {
        let out = child.wait_with_output().expect("wait bookmark create");
        if out.status.success() {
            successes += 1;
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            if err.contains("already exists") {
                already_exists += 1;
            }
        }
    }
    assert_eq!(successes, 1, "strictly one bookmark create may succeed");
    assert_eq!(
        already_exists,
        WORKERS - 1,
        "all losers must report already exists"
    );
}

#[test]
fn concurrent_ws_exec_commit_chains_without_orphans() {
    const WORKERS: usize = 4;
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    fs::write(root.join("f1"), "base\n").unwrap();
    run(&root, &["add", "f1"], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["kinetic", "enable"], "arks", "enable");
    let ws_dir = dir.path().join("ws-1");
    run(
        &root,
        &[
            "ws",
            "spawn",
            "w1",
            "--cow",
            "--dir",
            ws_dir.to_str().unwrap(),
        ],
        "arks",
        "ws spawn",
    );
    run(
        &root,
        &["ws", "exec", "w1", "--write", "h1", "--content", "z\n"],
        "arks",
        "ws write",
    );

    let children: Vec<_> = (0..WORKERS)
        .map(|i| {
            arks_cmd(
                &root,
                &["ws", "exec", "w1", "--commit", "-m", &format!("same{i}")],
                "arks",
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ws exec commit")
        })
        .collect();
    for (i, child) in children.into_iter().enumerate() {
        let out = child.wait_with_output().expect("wait ws exec commit");
        ok(&out, &format!("ws exec commit {i}"));
    }

    let log = run(&ws_dir, &["log", "--format=%s"], "git", "ws log");
    let mut got: Vec<&str> = log.lines().filter(|s| s.starts_with("same")).collect();
    got.sort_unstable();
    let want: Vec<String> = (0..WORKERS).map(|i| format!("same{i}")).collect();
    assert_eq!(
        got, want,
        "all workspace commits must form one linear branch:\n{log}"
    );
}

#[test]
fn swarm_integrate_canonicalizes_onto_aliases_head_and_refs() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    for i in 0..4 {
        fs::write(root.join(format!("a{i}.txt")), format!("base {i}\n")).unwrap();
    }
    run(&root, &["add", "."], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["branch", "trunk", "main"], "git", "branch");
    run(&root, &["kinetic", "enable"], "arks", "enable");

    let mut worktrees = Vec::new();
    let mut revs = Vec::new();
    for i in 0..4 {
        let wt = dir.path().join(format!("wt-{i}"));
        run(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                &format!("feat-{i}"),
                wt.to_str().unwrap(),
                "trunk",
            ],
            "git",
            "worktree add",
        );
        fs::write(wt.join(format!("a{i}.txt")), format!("base {i}\nwt-{i}\n")).unwrap();
        run(&wt, &["commit", "-am", &format!("wt-{i}")], "git", "commit");
        let rev = run(&wt, &["rev-parse", "HEAD"], "git", "rev-parse")
            .trim()
            .to_string();
        worktrees.push(wt);
        revs.push(rev);
    }

    let targets = ["trunk", "refs/heads/trunk", "heads/trunk"];
    let children: Vec<_> = worktrees[0..3]
        .iter()
        .zip(revs[0..3].iter())
        .zip(targets.iter())
        .map(|((wt, rev), target)| {
            arks_cmd(
                wt,
                &["swarm", "integrate", rev, "--onto", target, "--linear"],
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
        ok(&out, &format!("canonical alias integrate {i}"));
    }

    let trunk_log = run(&root, &["log", "--format=%s", "trunk"], "git", "log trunk");
    let mut got_trunk: Vec<&str> = trunk_log.lines().collect();
    got_trunk.sort_unstable();
    assert_eq!(got_trunk, vec!["init", "wt-0", "wt-1", "wt-2"]);

    // `--onto HEAD` in root checkout resolves symbolically to `refs/heads/main`.
    run(
        &root,
        &["swarm", "integrate", &revs[3], "--onto", "HEAD", "--linear"],
        "arks",
        "swarm integrate onto HEAD",
    );
    let main_log = run(&root, &["log", "--format=%s", "main"], "git", "log main");
    assert!(
        main_log.lines().any(|l| l == "wt-3"),
        "HEAD canonicalized to main:\n{main_log}"
    );
}

#[test]
fn swarm_integrate_zero_commit_lane_refused_without_landing_base() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    fs::write(root.join("base.txt"), "base\n").unwrap();
    run(&root, &["add", "base.txt"], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["checkout", "-b", "other"], "git", "checkout other");
    fs::write(root.join("other.txt"), "other\n").unwrap();
    run(&root, &["add", "other.txt"], "git", "add");
    run(&root, &["commit", "-m", "other-base"], "git", "commit");
    run(&root, &["checkout", "main"], "git", "checkout main");
    run(&root, &["kinetic", "enable"], "arks", "enable");
    run(
        &root,
        &["lane", "create", "empty-lane"],
        "arks",
        "create lane",
    );

    let before_other = run(&root, &["rev-parse", "other"], "git", "rev-parse other");
    let out = arks_cmd(
        &root,
        &[
            "swarm",
            "integrate",
            "empty-lane",
            "--onto",
            "other",
            "--linear",
        ],
        "arks",
    )
    .output()
    .expect("spawn integrate");
    assert!(
        !out.status.success(),
        "zero-commit lane must fail closed instead of integrating base_commit_oid"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no committed changes yet"), "stderr={err}");
    assert_eq!(
        run(&root, &["rev-parse", "other"], "git", "rev-parse other"),
        before_other
    );
}

#[test]
fn swarm_integrate_reconcile_bookmarks_skips_deleted_and_checked_out() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    fs::write(root.join("a.txt"), "base\n").unwrap();
    fs::write(root.join("b.txt"), "base\n").unwrap();
    run(&root, &["add", "."], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["branch", "trunk", "main"], "git", "branch");
    run(&root, &["kinetic", "enable"], "arks", "enable");

    // Sibling worktree with checked-out branch `bm-checked`.
    let wt_checked = dir.path().join("wt-checked");
    run(
        &root,
        &[
            "worktree",
            "add",
            "-b",
            "bm-checked",
            wt_checked.to_str().unwrap(),
            "trunk",
        ],
        "git",
        "worktree add checked",
    );
    fs::write(wt_checked.join("a.txt"), "checked\n").unwrap();
    run(
        &wt_checked,
        &["commit", "-am", "checked-commit"],
        "git",
        "commit checked",
    );
    let checked_rev = run(
        &wt_checked,
        &["rev-parse", "HEAD"],
        "git",
        "rev-parse checked",
    )
    .trim()
    .to_string();

    // Non-checked-out bookmark `bm-del` on a second commit.
    let wt_del = dir.path().join("wt-del");
    run(
        &root,
        &[
            "worktree",
            "add",
            "-b",
            "bm-del",
            wt_del.to_str().unwrap(),
            "trunk",
        ],
        "git",
        "worktree add del",
    );
    fs::write(wt_del.join("b.txt"), "del\n").unwrap();
    run(
        &wt_del,
        &["commit", "-am", "del-commit"],
        "git",
        "commit del",
    );
    let del_rev = run(&wt_del, &["rev-parse", "HEAD"], "git", "rev-parse del")
        .trim()
        .to_string();
    run(&wt_del, &["checkout", "--detach"], "git", "detach wt-del");

    let c_int = arks_cmd(
        &root,
        &[
            "swarm",
            "integrate",
            &checked_rev,
            &del_rev,
            "--onto",
            "trunk",
            "--linear",
        ],
        "arks",
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("spawn integrate");
    let c_del = arks_cmd(&root, &["bookmark", "delete", "bm-del"], "arks")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bookmark delete");

    ok(&c_int.wait_with_output().unwrap(), "swarm integrate");
    ok(&c_del.wait_with_output().unwrap(), "bookmark delete");

    // `bm-checked` stays at `checked_rev` (never clobbered while checked out in wt_checked).
    let bm_checked_after = run(
        &root,
        &["rev-parse", "refs/heads/bm-checked"],
        "git",
        "rev-parse",
    )
    .trim()
    .to_string();
    assert_eq!(bm_checked_after, checked_rev);

    // `bm-del` remains deleted (never resurrected by reconcile_integrated_bookmarks).
    let bm_del_check = arks_cmd(
        &root,
        &["show-ref", "--verify", "--quiet", "refs/heads/bm-del"],
        "git",
    )
    .output()
    .unwrap();
    assert!(
        !bm_del_check.status.success(),
        "deleted bookmark must not be resurrected"
    );
}

#[test]
fn ws_spawn_races_ws_spawn_and_ws_remove() {
    const WORKERS: usize = 4;
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    fs::write(root.join("f.txt"), "base\n").unwrap();
    run(&root, &["add", "f.txt"], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["kinetic", "enable"], "arks", "enable");

    let children: Vec<_> = (0..WORKERS)
        .map(|i| {
            let ws_dir = dir.path().join(format!("ws-race-{i}"));
            arks_cmd(
                &root,
                &[
                    "ws",
                    "spawn",
                    "race-ws",
                    "--cow",
                    "--dir",
                    ws_dir.to_str().unwrap(),
                ],
                "arks",
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ws")
        })
        .collect();
    let mut winners = 0usize;
    for child in children {
        if child.wait_with_output().unwrap().status.success() {
            winners += 1;
        }
    }
    assert_eq!(winners, 1, "strictly one concurrent ws spawn may succeed");

    // Race `ws remove` against another `ws spawn` on the same workspace ID.
    let c_rm = arks_cmd(&root, &["ws", "remove", "race-ws"], "arks")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ws remove");
    let ws_dir_next = dir.path().join("ws-race-next");
    let c_sp = arks_cmd(
        &root,
        &[
            "ws",
            "spawn",
            "race-ws",
            "--cow",
            "--dir",
            ws_dir_next.to_str().unwrap(),
        ],
        "arks",
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("spawn ws spawn");
    let rm_out = c_rm.wait_with_output().unwrap();
    let sp_out = c_sp.wait_with_output().unwrap();
    assert!(rm_out.status.success(), "ws remove succeeded");
    // Final registry must match actual colocated worktree state cleanly.
    let listed: serde_json::Value =
        serde_json::from_str(&run(&root, &["ws", "list", "--json"], "arks", "ws list")).unwrap();
    let arr = listed.as_array().unwrap();
    if sp_out.status.success() {
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["colocated"], true);
    } else {
        assert!(arr.is_empty());
    }
}

#[test]
fn ws_exec_commit_detects_stale_worktree_head_cas() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    fs::write(root.join("f.txt"), "base\n").unwrap();
    run(&root, &["add", "f.txt"], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["kinetic", "enable"], "arks", "enable");
    let ws_dir = dir.path().join("ws-stale");
    run(
        &root,
        &[
            "ws",
            "spawn",
            "w1",
            "--cow",
            "--dir",
            ws_dir.to_str().unwrap(),
        ],
        "arks",
        "ws spawn",
    );
    run(
        &root,
        &[
            "ws",
            "exec",
            "w1",
            "--write",
            "a.txt",
            "--content",
            "overlay\n",
        ],
        "arks",
        "ws write",
    );

    // Advance linked worktree externally via stock `git commit`.
    fs::write(ws_dir.join("ext.txt"), "external\n").unwrap();
    run(&ws_dir, &["add", "ext.txt"], "git", "git add");
    run(&ws_dir, &["commit", "-m", "external"], "git", "git commit");

    let out = arks_cmd(
        &root,
        &["ws", "exec", "w1", "--commit", "-m", "stale-overlay"],
        "arks",
    )
    .output()
    .expect("spawn ws commit");
    assert!(
        !out.status.success(),
        "ws exec --commit must refuse when worktree branch moved externally"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("moved externally"), "stderr={err}");

    let log = run(&ws_dir, &["log", "--format=%s"], "git", "ws log");
    assert!(
        log.lines().any(|l| l == "external"),
        "external commit kept:\n{log}"
    );
    assert!(
        !log.lines().any(|l| l == "stale-overlay"),
        "stale commit rejected:\n{log}"
    );
}

#[cfg(unix)]
#[test]
fn ws_exec_write_blocks_symlink_escape() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    fs::write(root.join("f.txt"), "base\n").unwrap();
    run(&root, &["add", "f.txt"], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["kinetic", "enable"], "arks", "enable");
    let ws_dir = dir.path().join("ws-sym");
    run(
        &root,
        &[
            "ws",
            "spawn",
            "w1",
            "--cow",
            "--dir",
            ws_dir.to_str().unwrap(),
        ],
        "arks",
        "ws spawn",
    );
    symlink(&outside, ws_dir.join("esc")).unwrap();

    let out = arks_cmd(
        &root,
        &[
            "ws",
            "exec",
            "w1",
            "--write",
            "esc/pwn.txt",
            "--content",
            "evil\n",
        ],
        "arks",
    )
    .output()
    .expect("spawn ws write");
    assert!(
        !out.status.success(),
        "symlink escape write must be refused"
    );
    assert!(
        !outside.join("pwn.txt").exists(),
        "outside target file must never be created"
    );
}

#[cfg(unix)]
#[test]
fn hook_reentrancy_same_lock_fails_fast_without_deadlock() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    run(&root, &["init", "-b", "main"], "git", "init");
    fs::write(root.join("f.txt"), "base\n").unwrap();
    run(&root, &["add", "f.txt"], "git", "add");
    run(&root, &["commit", "-m", "init"], "git", "commit");
    run(&root, &["kinetic", "enable"], "arks", "enable");
    let ws_dir = dir.path().join("ws-re");
    run(
        &root,
        &[
            "ws",
            "spawn",
            "w1",
            "--cow",
            "--dir",
            ws_dir.to_str().unwrap(),
        ],
        "arks",
        "ws spawn",
    );
    run(
        &root,
        &["ws", "exec", "w1", "--write", "f.txt", "--content", "v1\n"],
        "arks",
        "ws write",
    );

    let arks_bin = env!("CARGO_BIN_EXE_arks");
    let hook_path = root.join(".git/hooks/pre-commit");
    let err_log = dir.path().join("reentrant-err.log");
    let script = format!(
        "#!/bin/sh\n\"{arks_bin}\" ws exec w1 --read f.txt >/dev/null 2>\"{}\" \n",
        err_log.display()
    );
    fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
    fs::write(&hook_path, script).unwrap();
    fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();

    let started = Instant::now();
    let out = arks_cmd(
        &root,
        &["ws", "exec", "w1", "--commit", "-m", "reentrant"],
        "arks",
    )
    .output()
    .expect("spawn ws commit");
    let elapsed = started.elapsed();

    assert!(!out.status.success(), "reentrant lock must fail");
    assert!(
        elapsed < Duration::from_secs(5),
        "reentrant lock must fail fast (<5s), took {elapsed:?}"
    );
    let logged = fs::read_to_string(&err_log).unwrap_or_default();
    assert!(
        logged.contains("ARKS_ACTIVE_LOCKS") || logged.contains("reentrant lock"),
        "expected fast-fail reentrancy message, got:\n{logged}"
    );
}
