//! Batch 2A integration tests:
//! - Linked worktree shared durable/intent lease visibility (`common_dir`) and real `workspace_id`
//! - Cross-store `lease grant` vs `lease acquire` mutual exclusion under concurrency
//! - Dead `.lock` PID reclaim without metadata leak and D/F ref conflict + parent pruning

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Barrier};
use std::thread;
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, global_cfg: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .current_dir(cwd)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "arks")
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output()
        .expect("spawn arks")
}

fn assert_ok(out: &Output, label: &str) -> String {
    assert!(
        out.status.success(),
        "{label} failed (code {:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_repo_with_commit(root: &Path, global_cfg: &Path) {
    assert_ok(&run_arks(root, global_cfg, &["init", "-b", "main"]), "init");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
    assert_ok(&run_arks(root, global_cfg, &["add", "src/a.rs"]), "add");
    assert_ok(
        &run_arks(root, global_cfg, &["commit", "-m", "initial commit"]),
        "commit",
    );
}

#[test]
fn lease_linked_worktree_common_dir_and_real_workspace_id() {
    let dir = TempDir::new().unwrap();
    let global_cfg = dir.path().join("empty.gitconfig");
    fs::write(&global_cfg, "").unwrap();
    let main_dir = dir.path().join("main-repo");
    let wt_dir = dir.path().join("linked-wt");
    fs::create_dir_all(&main_dir).unwrap();

    init_repo_with_commit(&main_dir, &global_cfg);
    assert_ok(
        &run_arks(
            &main_dir,
            &global_cfg,
            &[
                "worktree",
                "add",
                "-b",
                "wt-lease",
                wt_dir.to_str().unwrap(),
            ],
        ),
        "worktree add",
    );

    assert_ok(
        &run_arks(
            &main_dir,
            &global_cfg,
            &[
                "lease",
                "grant",
                "path:src/durable.rs",
                "--holder",
                "alice",
                "--ttl",
                "120",
            ],
        ),
        "lease grant in main",
    );

    let acq_out = assert_ok(
        &run_arks(
            &wt_dir,
            &global_cfg,
            &[
                "lease",
                "acquire",
                "--path",
                "src/intent.rs",
                "--holder",
                "bob",
                "--ttl",
                "120",
                "--json",
            ],
        ),
        "lease acquire in linked worktree",
    );
    let acq_json: serde_json::Value = serde_json::from_str(&acq_out).expect("acquire json");
    let ws_id = acq_json["workspace_id"].as_str().expect("workspace_id");
    assert_ne!(
        ws_id, "default",
        "linked worktree must record real workspace_id"
    );
    assert!(!ws_id.is_empty(), "workspace_id must be non-empty");

    let list_out = assert_ok(
        &run_arks(&wt_dir, &global_cfg, &["lease", "list", "--json"]),
        "lease list --json from linked worktree",
    );
    let items: Vec<serde_json::Value> = serde_json::from_str(&list_out).expect("list json array");
    let has_resource = items.iter().any(|v| {
        v["kind"] == "resource"
            && v["resource_id"] == "path:src/durable.rs"
            && v["holder"] == "alice"
    });
    let has_intent = items.iter().any(|v| {
        v["kind"] == "intent" && v["resource_id"] == "path:src/intent.rs" && v["holder"] == "bob"
    });
    assert!(
        has_resource,
        "linked worktree lease list must include durable resource lease: {items:?}"
    );
    assert!(
        has_intent,
        "linked worktree lease list must include intent lease: {items:?}"
    );

    let res_only_out = assert_ok(
        &run_arks(
            &wt_dir,
            &global_cfg,
            &["lease", "list", "--resource-only", "--json"],
        ),
        "lease list --resource-only from linked worktree",
    );
    let res_only: Vec<serde_json::Value> = serde_json::from_str(&res_only_out).expect("res json");
    assert_eq!(res_only.len(), 1);
    assert_eq!(res_only[0]["resource_id"], "path:src/durable.rs");
}

#[test]
fn lease_cross_store_grant_vs_acquire_exclusion() {
    let dir = TempDir::new().unwrap();
    let global_cfg = dir.path().join("empty.gitconfig");
    fs::write(&global_cfg, "").unwrap();
    let repo_dir = dir.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    init_repo_with_commit(&repo_dir, &global_cfg);

    // Deterministic cross-store exclusion in both directions:
    // 1. Intent acquired -> durable grant rejected.
    assert_ok(
        &run_arks(
            &repo_dir,
            &global_cfg,
            &[
                "lease",
                "acquire",
                "--path",
                "src/seq_intent.rs",
                "--holder",
                "bob",
                "--ttl",
                "120",
            ],
        ),
        "sequential acquire",
    );
    let seq_grant_conflict = run_arks(
        &repo_dir,
        &global_cfg,
        &[
            "lease",
            "grant",
            "path:src/seq_intent.rs",
            "--holder",
            "alice",
            "--ttl",
            "120",
        ],
    );
    assert!(
        !seq_grant_conflict.status.success(),
        "durable grant overlapping active intent lease must fail"
    );

    // 2. Durable granted -> intent acquire rejected.
    assert_ok(
        &run_arks(
            &repo_dir,
            &global_cfg,
            &[
                "lease",
                "grant",
                "path:src/seq_durable.rs",
                "--holder",
                "alice",
                "--ttl",
                "120",
            ],
        ),
        "sequential grant",
    );
    let seq_acq_conflict = run_arks(
        &repo_dir,
        &global_cfg,
        &[
            "lease",
            "acquire",
            "--path",
            "src/seq_durable.rs",
            "--holder",
            "bob",
            "--ttl",
            "120",
        ],
    );
    assert!(
        !seq_acq_conflict.status.success(),
        "intent acquire overlapping active durable lease must fail"
    );

    for round in 0..6 {
        let resource_path = format!("src/hot_{round}.rs");
        let resource_id = format!("path:{resource_path}");
        let barrier = Arc::new(Barrier::new(2));

        let repo_a = repo_dir.clone();
        let cfg_a = global_cfg.clone();
        let res_id_a = resource_id.clone();
        let bar_a = Arc::clone(&barrier);
        let t_grant = thread::spawn(move || {
            bar_a.wait();
            run_arks(
                &repo_a,
                &cfg_a,
                &[
                    "lease", "grant", &res_id_a, "--holder", "alice", "--ttl", "120",
                ],
            )
        });

        let repo_b = repo_dir.clone();
        let cfg_b = global_cfg.clone();
        let path_b = resource_path.clone();
        let bar_b = Arc::clone(&barrier);
        let t_acquire = thread::spawn(move || {
            bar_b.wait();
            run_arks(
                &repo_b,
                &cfg_b,
                &[
                    "lease", "acquire", "--path", &path_b, "--holder", "bob", "--ttl", "120",
                ],
            )
        });

        let out_grant = t_grant.join().unwrap();
        let out_acquire = t_acquire.join().unwrap();

        assert_ne!(
            out_grant.status.success(),
            out_acquire.status.success(),
            "round {round}: exactly one of cross-store grant/acquire must win (grant={}, acquire={})",
            out_grant.status.success(),
            out_acquire.status.success()
        );
        let loser_err = if out_grant.status.success() {
            String::from_utf8_lossy(&out_acquire.stderr).to_lowercase()
        } else {
            String::from_utf8_lossy(&out_grant.stderr).to_lowercase()
        };
        assert!(
            !loser_err.contains("unknown") && !loser_err.contains("usage"),
            "round {round}: unexpected loser failure mode: {loser_err}"
        );

        let list_out = assert_ok(
            &run_arks(&repo_dir, &global_cfg, &["lease", "list", "--json"]),
            "lease list verify mutual exclusion",
        );
        let items: Vec<serde_json::Value> = serde_json::from_str(&list_out).unwrap();
        let matching: Vec<_> = items
            .iter()
            .filter(|v| v["resource_id"] == resource_id)
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "round {round}: cross-store race left {} active leases for {resource_id}: {items:?}",
            matching.len()
        );
    }
}

#[test]
fn dead_reflock_reclaim_no_metadata_leak_and_df_conflict_e2e() {
    let dir = TempDir::new().unwrap();
    let global_cfg = dir.path().join("empty.gitconfig");
    fs::write(&global_cfg, "").unwrap();
    let repo_dir = dir.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    init_repo_with_commit(&repo_dir, &global_cfg);

    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            std::env::var("COMPUTERNAME")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_owned());

    let feat_lock = repo_dir.join(".git/refs/heads/feat.lock");
    fs::create_dir_all(feat_lock.parent().unwrap()).unwrap();
    let ts_ms: u64 = if cfg!(target_os = "linux") {
        9_999_999_999_999
    } else {
        0
    };
    fs::write(
        &feat_lock,
        format!("pid=999999\nhost={host}\nts_ms={ts_ms}\ntoken=77\n"),
    )
    .unwrap();

    // Dead PID lock is reclaimed immediately and the written ref contains a clean OID.
    assert_ok(
        &run_arks(&repo_dir, &global_cfg, &["branch", "feat"]),
        "branch feat",
    );
    let feat_raw = fs::read_to_string(repo_dir.join(".git/refs/heads/feat")).unwrap();
    let trimmed = feat_raw.trim();
    assert!(
        trimmed.len() == 40 && trimmed.chars().all(|c| c.is_ascii_hexdigit()),
        "expected 40-char OID in refs/heads/feat, got {feat_raw:?}"
    );
    assert!(
        !feat_raw.contains("pid=") && !feat_raw.contains("token="),
        "ref lock metadata leaked into ref file: {feat_raw:?}"
    );

    // D/F conflict: existing file ref `feat` blocks creating `feat/leaf`.
    let nested_fail = run_arks(&repo_dir, &global_cfg, &["branch", "feat/leaf"]);
    assert!(
        !nested_fail.status.success(),
        "creating feat/leaf while feat exists must fail"
    );
    assert_eq!(
        fs::read_to_string(repo_dir.join(".git/refs/heads/feat"))
            .unwrap()
            .trim(),
        trimmed
    );

    // Deleting `feat` then creating `feat/leaf`, deleting `feat/leaf` prunes parent dir
    // so `feat` can be created again cleanly.
    assert_ok(
        &run_arks(&repo_dir, &global_cfg, &["branch", "-D", "feat"]),
        "delete feat",
    );
    assert_ok(
        &run_arks(&repo_dir, &global_cfg, &["branch", "feat/leaf"]),
        "branch feat/leaf",
    );
    let parent_fail = run_arks(&repo_dir, &global_cfg, &["branch", "feat"]);
    assert!(
        !parent_fail.status.success(),
        "creating feat while feat/leaf exists must fail"
    );
    assert_ok(
        &run_arks(&repo_dir, &global_cfg, &["branch", "-D", "feat/leaf"]),
        "delete feat/leaf",
    );
    assert_ok(
        &run_arks(&repo_dir, &global_cfg, &["branch", "feat"]),
        "recreate feat after prune",
    );
}
