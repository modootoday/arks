//! End-to-end CLI integration tests for Kinetic Virtual Lanes (`arks lane`),
//! First-Class Bookmarks (`arks bookmark`), `ARKS_LANE` + `arks lease --lane`,
//! unified `worktree` <-> `ws` + `sl` + `ui`, `--share-cache`, and strict
//! `ARKS_PERSONALITY=git|gh` isolation.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Lanes Tester")
        .env("GIT_AUTHOR_EMAIL", "lanes@example.com")
        .env("GIT_COMMITTER_NAME", "Lanes Tester")
        .env("GIT_COMMITTER_EMAIL", "lanes@example.com")
        .env("ARKS_ACTOR", "lanes-tester");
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

fn stock_git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn assert_git_fsck_clean(cwd: &Path) {
    if !stock_git_available() {
        return;
    }
    // arks-oracle: stock git fsck verifies .git purity in test suite.
    let out = Command::new("git")
        .args(["fsck", "--full", "--strict"])
        .current_dir(cwd)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .output()
        .expect("spawn git fsck");
    assert!(
        out.status.success(),
        "git fsck --full --strict failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn e2e_two_lane_disjoint_edits_independent_commits_undo_push_and_fsck() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("repo");
    let bare_remote = dir.path().join("remote.git");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&bare_remote).unwrap();

    assert_ok(
        &run_arks(&bare_remote, &["init", "--bare", "-b", "main"], &[]),
        "init bare remote",
    );
    assert_ok(
        &run_arks(&root, &["init", "--kinetic", "-b", "main"], &[]),
        "init kinetic",
    );
    assert_ok(
        &run_arks(
            &root,
            &["remote", "add", "origin", bare_remote.to_str().unwrap()],
            &[],
        ),
        "remote add",
    );

    let mut lines: Vec<String> = (1..=20).map(|i| format!("// line {i}")).collect();
    lines[1] = "pub fn alpha() -> i32 { 1 }".to_string();
    lines[17] = "pub fn beta() -> i32 { 2 }".to_string();
    let base_content = format!("{}\n", lines.join("\n"));
    fs::write(root.join("shared.rs"), &base_content).unwrap();
    assert_ok(&run_arks(&root, &["add", "shared.rs"], &[]), "add shared");
    assert_ok(
        &run_arks(&root, &["commit", "-m", "chore: base"], &[]),
        "commit base",
    );

    // Create two concurrent virtual lanes on the same working directory.
    assert_ok(
        &run_arks(
            &root,
            &["lane", "create", "a", "--intent", "alpha", "--json"],
            &[],
        ),
        "create lane a",
    );
    assert_ok(
        &run_arks(
            &root,
            &["lane", "create", "b", "--intent", "beta", "--json"],
            &[],
        ),
        "create lane b",
    );

    // Edit disjoint hunks in the same file + separate files.
    let mut edited = lines.clone();
    edited[1] = "pub fn alpha() -> i32 { 100 }".to_string();
    edited[17] = "pub fn beta() -> i32 { 200 }".to_string();
    fs::write(root.join("shared.rs"), format!("{}\n", edited.join("\n"))).unwrap();
    fs::write(root.join("a_only.rs"), "pub fn only_a() {}\n").unwrap();
    fs::write(root.join("b_only.rs"), "pub fn only_b() {}\n").unwrap();

    assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "assign",
                "shared.rs:2-2",
                "a_only.rs",
                "--lane",
                "a",
                "--json",
            ],
            &[],
        ),
        "assign lane a",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "assign",
                "shared.rs:18-18",
                "b_only.rs",
                "--lane",
                "b",
                "--json",
            ],
            &[],
        ),
        "assign lane b",
    );

    // Commit ONLY lane a; lane b's uncommitted edits must stay intact in working tree.
    let commit_a_out = assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "a",
                "-m",
                "feat(a): update alpha",
                "--json",
            ],
            &[],
        ),
        "commit lane a",
    );
    let commit_a_json: serde_json::Value = serde_json::from_str(&commit_a_out).unwrap();
    let oid_a = commit_a_json["commit_oid"].as_str().unwrap();

    let a_shared = assert_ok(
        &run_arks(&root, &["show", &format!("{oid_a}:shared.rs")], &[]),
        "show a:shared.rs",
    );
    assert!(
        a_shared.contains("100"),
        "lane a commit must contain alpha=100"
    );
    assert!(
        !a_shared.contains("200"),
        "lane a commit must NOT contain beta=200"
    );
    let a_tree = assert_ok(
        &run_arks(&root, &["ls-tree", "--name-only", "-r", oid_a], &[]),
        "ls-tree a",
    );
    assert!(a_tree.contains("a_only.rs"));
    assert!(!a_tree.contains("b_only.rs"));

    let wt_after_a = fs::read_to_string(root.join("shared.rs")).unwrap();
    assert!(wt_after_a.contains("100") && wt_after_a.contains("200"));
    assert!(root.join("b_only.rs").is_file());

    // Push lane a cleanly via `arks lane push` before committing lane b.
    let push_out = assert_ok(
        &run_arks(
            &root,
            &["lane", "push", "a", "--remote", "origin", "--json"],
            &[],
        ),
        "lane push a",
    );
    let push_json: serde_json::Value = serde_json::from_str(&push_out).unwrap();
    assert_eq!(push_json["ok"], true);
    assert_eq!(push_json["refname"], "refs/heads/a");

    let remote_ref = assert_ok(
        &run_arks(&bare_remote, &["rev-parse", "refs/heads/a"], &[]),
        "verify remote ref",
    );
    assert_eq!(remote_ref.trim(), oid_a);

    // Commit ONLY lane b.
    let commit_b_out = assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "b",
                "-m",
                "feat(b): update beta",
                "--json",
            ],
            &[],
        ),
        "commit lane b",
    );
    let commit_b_json: serde_json::Value = serde_json::from_str(&commit_b_out).unwrap();
    let oid_b = commit_b_json["commit_oid"].as_str().unwrap();

    let b_shared = assert_ok(
        &run_arks(&root, &["show", &format!("{oid_b}:shared.rs")], &[]),
        "show b:shared.rs",
    );
    assert!(
        b_shared.contains("200"),
        "lane b commit must contain beta=200"
    );
    assert!(
        !b_shared.contains("100"),
        "lane b commit must NOT contain alpha=100"
    );

    // Undo preview + undo reverses lane b's commit cleanly.
    let preview_out = assert_ok(
        &run_arks(&root, &["undo", "--preview", "--json"], &[]),
        "undo preview",
    );
    assert!(serde_json::from_str::<serde_json::Value>(&preview_out).is_ok());

    let undo_out = assert_ok(&run_arks(&root, &["undo", "--json"], &[]), "undo lane b");
    let undo_json: serde_json::Value = serde_json::from_str(&undo_out).unwrap();
    assert_eq!(undo_json["ok"], true);

    let lanes_after_undo: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "list", "--json"], &[]),
        "lane list after undo",
    ))
    .unwrap();
    let lane_b = lanes_after_undo
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "b")
        .unwrap();
    assert_eq!(
        lane_b["head_commit_oid"], lane_b["base_commit_oid"],
        "undone lane b must return to base_commit_oid"
    );
    assert!(
        lane_b["owned_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "b_only.rs"),
        "undone lane b must restore pending owned_files"
    );

    // Unapply and re-apply lane b cleanly.
    assert_ok(
        &run_arks(&root, &["lane", "unapply", "b", "--json"], &[]),
        "unapply b",
    );
    assert!(
        !root.join("b_only.rs").exists(),
        "unapply strips lane b file"
    );
    assert_ok(
        &run_arks(&root, &["lane", "apply", "b", "--json"], &[]),
        "apply b",
    );
    assert!(
        root.join("b_only.rs").is_file(),
        "apply restores lane b file"
    );

    assert_git_fsck_clean(&root);
}

#[test]
fn e2e_arks_lane_env_and_lease_acquire_lane_auto_attribution() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(
        &run_arks(root, &["init", "--kinetic", "-b", "main"], &[]),
        "init kinetic",
    );
    fs::write(root.join("README.md"), "# lanes\n").unwrap();
    assert_ok(&run_arks(root, &["add", "README.md"], &[]), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "base"], &[]), "commit");

    assert_ok(
        &run_arks(root, &["lane", "create", "lane-x"], &[]),
        "create x",
    );
    assert_ok(
        &run_arks(root, &["lane", "create", "lane-y"], &[]),
        "create y",
    );

    // Reject traversal lane name on lease acquire.
    let bad_lease = run_arks(
        root,
        &[
            "lease", "acquire", "--path", "src/y", "--lane", "../evil", "--holder", "agent-y",
        ],
        &[],
    );
    assert!(!bad_lease.status.success());

    // Acquire lane-bound lease for lane-y.
    let acq_out = assert_ok(
        &run_arks(
            root,
            &[
                "lease", "acquire", "--path", "src/y", "--lane", "lane-y", "--holder", "agent-y",
                "--json",
            ],
            &[],
        ),
        "acquire --lane",
    );
    let acq_json: serde_json::Value = serde_json::from_str(&acq_out).unwrap();
    assert_eq!(acq_json["lane"], "lane-y");

    let list_out = assert_ok(
        &run_arks(root, &["lease", "list", "--intent-only", "--json"], &[]),
        "lease list",
    );
    let list_json: serde_json::Value = serde_json::from_str(&list_out).unwrap();
    assert_eq!(list_json[0]["lane"], "lane-y");

    let chk = run_arks(
        root,
        &[
            "lease",
            "check",
            "--path",
            "src/y/lib.rs",
            "--holder",
            "other-agent",
            "--json",
        ],
        &[],
    );
    assert!(!chk.status.success());
    let chk_json: serde_json::Value =
        serde_json::from_slice(&chk.stdout).expect("lease check json");
    assert_eq!(chk_json["lane"], "lane-y");

    // Write files in src/x and src/y, then check status under ARKS_LANE=lane-x.
    fs::create_dir_all(root.join("src/x")).unwrap();
    fs::create_dir_all(root.join("src/y")).unwrap();
    fs::write(root.join("src/x/mod.rs"), "pub fn x() {}\n").unwrap();
    fs::write(root.join("src/y/mod.rs"), "pub fn y() {}\n").unwrap();

    let status_x = assert_ok(
        &run_arks(
            root,
            &["lane", "status", "--json"],
            &[("ARKS_LANE", "lane-x")],
        ),
        "status with ARKS_LANE=lane-x",
    );
    let sx_json: serde_json::Value = serde_json::from_str(&status_x).unwrap();
    assert_eq!(sx_json["lanes"][0]["lane"]["name"], "lane-x");
    assert!(
        sx_json["lanes"][0]["lane"]["owned_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "src/x/mod.rs"),
        "src/x/mod.rs must auto-attribute to ARKS_LANE=lane-x: {status_x}"
    );

    let status_y = assert_ok(
        &run_arks(root, &["lane", "status", "lane-y", "--json"], &[]),
        "status lane-y",
    );
    let sy_json: serde_json::Value = serde_json::from_str(&status_y).unwrap();
    assert!(
        sy_json["lanes"][0]["lane"]["owned_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "src/y/mod.rs"),
        "src/y/mod.rs must auto-attribute to leased lane-y: {status_y}"
    );

    // `arks draft` refuses while applied lanes hold work (#993): it would take
    // both lanes' edits into one anonymous commit.
    fs::write(root.join("src/x/extra.rs"), "pub fn extra() {}\n").unwrap();
    let draft = run_arks(
        root,
        &["draft", "-m", "draft with lane", "--json"],
        &[("ARKS_LANE", "lane-x")],
    );
    assert!(!draft.status.success(), "draft must refuse");
    let draft_err = format!(
        "{}{}",
        String::from_utf8_lossy(&draft.stdout),
        String::from_utf8_lossy(&draft.stderr)
    );
    assert!(
        draft_err.contains("lane-x") && draft_err.contains("lane-y"),
        "refusal must name the lanes: {draft_err}"
    );

    // A new file under ARKS_LANE=lane-x still binds to lane-x through `lane status`.
    assert_ok(
        &run_arks(
            root,
            &["lane", "status", "--json"],
            &[("ARKS_LANE", "lane-x")],
        ),
        "status with ARKS_LANE after new file",
    );
    let list_after_draft: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["lane", "list", "--json"], &[]),
        "lane list",
    ))
    .unwrap();
    let lx = list_after_draft
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "lane-x")
        .unwrap();
    assert!(
        lx["owned_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "src/x/extra.rs"),
        "lane status must trigger ARKS_LANE auto-attribution"
    );
}

#[test]
fn e2e_bookmark_create_amend_auto_advance_and_git_ref_sync() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(
        &run_arks(root, &["init", "--kinetic", "-b", "main"], &[]),
        "init",
    );
    fs::write(root.join("app.txt"), "v1\n").unwrap();
    assert_ok(&run_arks(root, &["add", "app.txt"], &[]), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "trunk"], &[]), "commit");

    assert_ok(&run_arks(root, &["draft", "-m", "feat v1"], &[]), "draft");
    fs::write(root.join("feat.txt"), "step1\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snapshot");

    let bm_create = assert_ok(
        &run_arks(
            root,
            &["kinetic", "bookmark", "create", "feat-bm", "--json"],
            &[],
        ),
        "bookmark create",
    );
    let bm_json: serde_json::Value = serde_json::from_str(&bm_create).unwrap();
    let initial_oid = bm_json["target_oid"].as_str().unwrap().to_string();
    let change_uid = bm_json["change_uid"].as_str().unwrap().to_string();

    // Edit file and run `arks amend` -> bookmark + refs/heads/feat-bm must advance!
    fs::write(root.join("feat.txt"), "step2\n").unwrap();
    let amend_out = assert_ok(
        &run_arks(root, &["amend", "-m", "feat v2", "--json"], &[]),
        "amend",
    );
    let amend_json: serde_json::Value = serde_json::from_str(&amend_out).unwrap();
    let new_oid = amend_json["commit_oid"].as_str().unwrap().to_string();
    assert_ne!(initial_oid, new_oid);

    let list_out = assert_ok(
        &run_arks(root, &["bookmark", "list", "--json"], &[]),
        "bookmark list",
    );
    let list_json: serde_json::Value = serde_json::from_str(&list_out).unwrap();
    let feat = list_json
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["name"] == "feat-bm")
        .expect("feat-bm present");
    assert_eq!(feat["target_oid"], new_oid);
    assert_eq!(feat["change_uid"], change_uid);
    assert_eq!(feat["git_ref_oid"], new_oid);

    let git_ref = assert_ok(
        &run_arks(root, &["rev-parse", "refs/heads/feat-bm"], &[]),
        "rev-parse feat-bm",
    );
    assert_eq!(git_ref.trim(), new_oid);

    // Rename and delete lifecycle.
    assert_ok(
        &run_arks(
            root,
            &["bookmark", "rename", "feat-bm", "feat-renamed", "--json"],
            &[],
        ),
        "bookmark rename",
    );
    assert!(
        run_arks(root, &["rev-parse", "refs/heads/feat-renamed"], &[])
            .status
            .success()
    );
    assert_ok(
        &run_arks(root, &["bookmark", "delete", "feat-renamed", "--json"], &[]),
        "bookmark delete",
    );
    assert_git_fsck_clean(root);
}

#[test]
fn e2e_worktree_ws_unification_and_classic_zero_sidecar_noop() {
    let dir = TempDir::new().unwrap();

    // 1. Classic non-Kinetic repo: `worktree add` MUST NOT create `.git/arks/kinetic`.
    let classic = dir.path().join("classic");
    fs::create_dir_all(&classic).unwrap();
    assert_ok(
        &run_arks(&classic, &["init", "-b", "main"], &[]),
        "classic init",
    );
    fs::write(classic.join("a.txt"), "classic\n").unwrap();
    assert_ok(&run_arks(&classic, &["add", "a.txt"], &[]), "classic add");
    assert_ok(
        &run_arks(&classic, &["commit", "-m", "init"], &[]),
        "classic commit",
    );

    let classic_wt = dir.path().join("wt-classic");
    assert_ok(
        &run_arks(
            &classic,
            &[
                "worktree",
                "add",
                classic_wt.to_str().unwrap(),
                "-b",
                "wt-c",
            ],
            &[],
        ),
        "classic worktree add",
    );
    assert!(
        !classic.join(".git/arks/kinetic").exists(),
        "classic non-Kinetic worktree add must NOT create .git/arks/kinetic"
    );
    // Read-only lane/bookmark inspection on classic repo also leaves .git/arks/kinetic absent.
    assert_ok(
        &run_arks(&classic, &["lane", "list", "--json"], &[]),
        "classic lane list",
    );
    assert_ok(
        &run_arks(&classic, &["bookmark", "list", "--json"], &[]),
        "classic bookmark list",
    );
    assert!(!classic.join(".git/arks/kinetic").exists());

    // 2. Kinetic repo: `worktree add` registers in `ws list`, `sl`, and `ui --check`;
    //    `worktree remove` unregisters cleanly.
    let kinetic = dir.path().join("kinetic");
    fs::create_dir_all(&kinetic).unwrap();
    assert_ok(
        &run_arks(&kinetic, &["init", "--kinetic", "-b", "main"], &[]),
        "kinetic init",
    );
    fs::write(kinetic.join("k.txt"), "kinetic\n").unwrap();
    assert_ok(&run_arks(&kinetic, &["add", "k.txt"], &[]), "kinetic add");
    assert_ok(
        &run_arks(&kinetic, &["commit", "-m", "base"], &[]),
        "kinetic commit",
    );

    let wt_k1 = dir.path().join("wt-k1");
    assert_ok(
        &run_arks(
            &kinetic,
            &["worktree", "add", wt_k1.to_str().unwrap(), "-b", "wt-k1"],
            &[],
        ),
        "kinetic worktree add",
    );

    let ws_list: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&kinetic, &["ws", "list", "--json"], &[]),
        "ws list after worktree add",
    ))
    .unwrap();
    assert!(
        ws_list
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["workspace_id"] == "wt-k1" && w["tier"] == "physical"),
        "wt-k1 must appear in arks ws list --json: {ws_list}"
    );

    let sl_list: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&kinetic, &["sl", "--json"], &[]),
        "sl after worktree add",
    ))
    .unwrap();
    assert!(
        sl_list
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["workspaces"]
                .as_array()
                .is_some_and(|ws| ws.iter().any(|w| w["id"] == "wt-k1"))),
        "wt-k1 must appear in arks sl --json: {sl_list}"
    );

    let ui_check: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&kinetic, &["ui", "--check", "--json"], &[]),
        "ui --check --json",
    ))
    .unwrap();
    assert!(
        ui_check["physical_worktrees"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == "wt-k1"),
        "wt-k1 must appear in arks ui --check --json"
    );

    assert_ok(
        &run_arks(
            &kinetic,
            &["worktree", "remove", wt_k1.to_str().unwrap()],
            &[],
        ),
        "kinetic worktree remove",
    );
    let ws_after: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&kinetic, &["ws", "list", "--json"], &[]),
        "ws list after worktree remove",
    ))
    .unwrap();
    assert!(
        !ws_after
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["workspace_id"] == "wt-k1"),
        "wt-k1 must unregister on worktree remove: {ws_after}"
    );
}

#[test]
fn e2e_ws_spawn_cow_share_cache_and_traversal_rejection() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(&root).unwrap();

    assert_ok(
        &run_arks(&root, &["init", "--kinetic", "-b", "main"], &[]),
        "init",
    );
    fs::create_dir_all(root.join(".arks/profiles")).unwrap();
    fs::write(
        root.join(".arks/profiles/rust.toml"),
        "include = [\"src/**\"]\nexclude = []\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    assert_ok(&run_arks(&root, &["add", "."], &[]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "base"], &[]), "commit");

    // Traversal and `.git` rejection.
    for bad in ["../escape", ".git", "C:/abs", "a/../b"] {
        let out = run_arks(
            &root,
            &[
                "ws",
                "spawn",
                "bad-ws",
                "--cow",
                "--profile",
                "rust",
                &format!("--share-cache={bad}"),
            ],
            &[],
        );
        assert!(
            !out.status.success(),
            "expected --share-cache={bad} to fail closed"
        );
    }

    // Valid `--share-cache` on `--cow --profile rust`: succeeds or fails closed on Windows 1314 symlink privilege.
    let spawn = run_arks(
        &root,
        &[
            "ws",
            "spawn",
            "cow-cache",
            "--cow",
            "--profile",
            "rust",
            "--share-cache",
            "--json",
        ],
        &[],
    );
    if spawn.status.success() {
        let v: serde_json::Value = serde_json::from_slice(&spawn.stdout).unwrap();
        let paths = v["shared_cache_paths"].as_array().unwrap();
        assert!(paths.iter().any(|p| p == "target"));
        let list: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(&root, &["ws", "list", "--json"], &[]),
            "ws list",
        ))
        .unwrap();
        let entry = list
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["workspace_id"] == "cow-cache")
            .unwrap();
        assert!(
            entry["shared_cache_paths"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p == "target")
        );
    } else {
        // `--json` failures are reported once, as the stdout envelope (#898).
        let report = String::from_utf8_lossy(&spawn.stdout);
        assert!(
            cfg!(windows) && report.contains("1314"),
            "unexpected ws spawn --share-cache failure: {report}"
        );
    }
}

#[test]
fn e2e_git_and_gh_personalities_reject_lane_and_bookmark() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    for pers in ["git", "gh"] {
        for sub in [
            &["lane", "list"][..],
            &["bookmark", "list"][..],
            &["kinetic", "lane", "list"][..],
        ] {
            let out = run_arks(root, sub, &[("ARKS_PERSONALITY", pers)]);
            assert!(
                !out.status.success(),
                "{pers} personality must reject {:?}",
                sub
            );
        }
        let help_json = assert_ok(
            &run_arks(root, &["help", "--json"], &[("ARKS_PERSONALITY", pers)]),
            "help --json",
        );
        let parsed: serde_json::Value = serde_json::from_str(&help_json).unwrap();
        let cmds = parsed["commands"].as_array().unwrap();
        assert!(
            !cmds
                .iter()
                .any(|c| c["name"] == "lane" || c["name"] == "bookmark")
        );
    }
}

#[test]
fn issue_871_kinetic_commands_accept_git_revision_syntax() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "init");
    fs::write(root.join("a.txt"), "one\n").unwrap();
    assert_ok(&run_arks(root, &["add", "a.txt"], &[]), "add 1");
    assert_ok(&run_arks(root, &["commit", "-m", "first"], &[]), "commit 1");
    let c1 = assert_ok(&run_arks(root, &["rev-parse", "HEAD"], &[]), "rev-parse c1")
        .trim()
        .to_string();

    fs::write(root.join("a.txt"), "two\n").unwrap();
    assert_ok(&run_arks(root, &["add", "a.txt"], &[]), "add 2");
    assert_ok(
        &run_arks(root, &["commit", "-m", "second"], &[]),
        "commit 2",
    );
    let c2 = assert_ok(&run_arks(root, &["rev-parse", "HEAD"], &[]), "rev-parse c2")
        .trim()
        .to_string();

    assert_ok(
        &run_arks(root, &["kinetic", "enable"], &[]),
        "kinetic enable",
    );

    // 1. `arks revset` accepts Git revision syntax: `HEAD~1`, `main~1`, `HEAD^`, `HEAD@{0}`.
    for (expr, expected) in [
        ("HEAD~1", &c1),
        ("main~1", &c1),
        ("HEAD^", &c1),
        ("HEAD@{0}", &c2),
    ] {
        let out = assert_ok(
            &run_arks(root, &["revset", expr, "--json"], &[]),
            &format!("revset {expr}"),
        );
        let rows: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(rows[0]["commit_oid"], expected.as_str(), "expr={expr}");
    }

    // 2. `arks sl -r HEAD~1` succeeds cleanly.
    let sl_out = assert_ok(
        &run_arks(root, &["sl", "-r", "HEAD~1", "--json"], &[]),
        "sl -r HEAD~1",
    );
    assert!(sl_out.contains(&c1), "sl missing {c1}: {sl_out}");

    // 3. `lane create --from HEAD~1` resolves to c1 instead of building `refs/heads/HEAD~1`.
    let lane_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            root,
            &[
                "lane",
                "create",
                "lx",
                "--from",
                "HEAD~1",
                "--no-apply",
                "--json",
            ],
            &[],
        ),
        "lane create --from HEAD~1",
    ))
    .unwrap();
    assert_eq!(lane_json["base_commit_oid"], c1);

    // 4. `sandbox fork --from HEAD~1` & `ws spawn --from HEAD~1` accept `HEAD~1`.
    assert_ok(
        &run_arks(
            root,
            &["sandbox", "fork", "--count", "1", "--from", "HEAD~1"],
            &[],
        ),
        "sandbox fork --from HEAD~1",
    );
    assert_ok(
        &run_arks(
            root,
            &["ws", "spawn", "wq", "--in-memory", "--from", "HEAD~1"],
            &[],
        ),
        "ws spawn --from HEAD~1",
    );

    // 5. `bookmark move bk --to HEAD~1` and `swarm integrate HEAD@{0} --onto main`.
    assert_ok(
        &run_arks(root, &["bookmark", "create", "bk"], &[]),
        "bookmark create",
    );
    assert_ok(
        &run_arks(
            root,
            &[
                "bookmark",
                "move",
                "bk",
                "--to",
                "HEAD~1",
                "--allow-backwards",
            ],
            &[],
        ),
        "bookmark move --to HEAD~1",
    );
    let sw = assert_ok(
        &run_arks(
            root,
            &["swarm", "integrate", "HEAD@{0}", "--onto", "main", "--json"],
            &[],
        ),
        "swarm integrate HEAD@{0}",
    );
    let sw_json: serde_json::Value = serde_json::from_str(&sw).unwrap();
    assert_eq!(sw_json["ok"], true);

    // 6. Invalid revision error explains both Git and revset syntax.
    let bad = run_arks(root, &["revset", "HEAD~999"], &[]);
    assert!(!bad.status.success());
    let bad_err = String::from_utf8_lossy(&bad.stderr);
    assert!(
        bad_err.contains("@-") && bad_err.contains("HEAD~1"),
        "expected syntax hint, got: {bad_err}"
    );
}

#[test]
fn issue_859_868_869_870_safety_guards_and_op_restore() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "init");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::write(root.join("pkg-a/x"), "1\n").unwrap();
    fs::write(root.join("notes.txt"), "1\n").unwrap();
    assert_ok(&run_arks(root, &["add", "-A"], &[]), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "init"], &[]), "commit");
    assert_ok(&run_arks(root, &["kinetic", "enable"], &[]), "enable");

    let op_log: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["op", "log", "--json"], &[]),
        "op log",
    ))
    .unwrap();
    let before_op = op_log[0]["op_id"].as_str().unwrap().to_string();

    // #869: cannot delete checked-out bookmark `main`.
    let del_bm = run_arks(root, &["bookmark", "delete", "main"], &[]);
    assert!(
        !del_bm.status.success(),
        "must refuse deleting checked-out main"
    );
    let sym = assert_ok(&run_arks(root, &["symbolic-ref", "HEAD"], &[]), "sym head");
    assert_eq!(sym.trim(), "refs/heads/main");

    // Create lane `la`, acquire lease, commit `pkg-a/x = "2\n"`.
    assert_ok(
        &run_arks(root, &["lane", "create", "la"], &[]),
        "lane create",
    );
    assert_ok(
        &run_arks(
            root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease acquire",
    );
    fs::write(root.join("pkg-a/x"), "2\n").unwrap();
    assert_ok(
        &run_arks(root, &["lane", "commit", "la", "-m", "two"], &[]),
        "lane commit la",
    );
    let la_rev = assert_ok(
        &run_arks(root, &["rev-parse", "refs/arks/lanes/la"], &[]),
        "rev-parse la",
    );
    let la_rev = la_rev.trim().to_string();

    // #859 part A: unrelated uncommitted tracked file + untracked file survive swarm integrate!
    fs::write(root.join("notes.txt"), "unsaved human work\n").unwrap();
    fs::write(root.join("draft.md"), "untracked draft\n").unwrap();
    let sw_ok = assert_ok(
        &run_arks(
            root,
            &[
                "swarm",
                "integrate",
                &la_rev,
                "--onto",
                "main",
                "--linear",
                "--json",
            ],
            &[],
        ),
        "swarm integrate preserves unrelated dirty tree",
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&sw_ok).unwrap()["ok"],
        true
    );
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).unwrap(),
        "unsaved human work\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("draft.md")).unwrap(),
        "untracked draft\n"
    );
    assert_eq!(fs::read_to_string(root.join("pkg-a/x")).unwrap(), "2\n");

    // #859 part B: colliding dirty tracked file on target path refuses cleanly!
    fs::create_dir_all(root.join("pkg-b")).unwrap();
    fs::write(root.join("pkg-b/y"), "1\n").unwrap();
    assert_ok(&run_arks(root, &["add", "pkg-b/y"], &[]), "add pkg-b");
    assert_ok(
        &run_arks(root, &["commit", "-m", "add pkg-b"], &[]),
        "commit pkg-b",
    );
    assert_ok(
        &run_arks(root, &["lane", "create", "lb"], &[]),
        "lane create lb",
    );
    assert_ok(
        &run_arks(
            root,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "b", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease acquire lb",
    );
    fs::write(root.join("pkg-b/y"), "2\n").unwrap();
    assert_ok(
        &run_arks(root, &["lane", "commit", "lb", "-m", "three"], &[]),
        "lane commit three",
    );
    let lb_rev3 = assert_ok(
        &run_arks(root, &["rev-parse", "refs/arks/lanes/lb"], &[]),
        "rev-parse lb 3",
    )
    .trim()
    .to_string();
    fs::write(root.join("pkg-b/y"), "unsaved local conflict\n").unwrap();
    let sw_fail = run_arks(
        root,
        &["swarm", "integrate", &lb_rev3, "--onto", "main", "--linear"],
        &[],
    );
    assert!(!sw_fail.status.success());
    assert_eq!(
        fs::read_to_string(root.join("pkg-b/y")).unwrap(),
        "unsaved local conflict\n"
    );

    // #868: ws remove refuses dirty/untracked workspace without --force, ws exec --delete rejects missing path.
    assert_ok(
        &run_arks(root, &["ws", "spawn", "w1", "--cow"], &[]),
        "ws spawn w1",
    );
    let ws_list: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["ws", "list", "--json"], &[]),
        "ws list",
    ))
    .unwrap();
    let ws_arr = ws_list
        .as_array()
        .or_else(|| ws_list.get("workspaces").and_then(|v| v.as_array()))
        .unwrap();
    let w1_root = std::path::PathBuf::from(
        ws_arr.iter().find(|w| w["workspace_id"] == "w1").unwrap()["root_path"]
            .as_str()
            .unwrap(),
    );
    fs::write(w1_root.join("pkg-a/x"), "unsaved ws work\n").unwrap();
    fs::write(w1_root.join("newfile.txt"), "new\n").unwrap();

    let rm_refused = run_arks(root, &["ws", "remove", "w1"], &[]);
    assert!(!rm_refused.status.success());
    assert!(w1_root.exists());

    let exec_del_missing = run_arks(root, &["ws", "exec", "w1", "--delete", "no/such/file"], &[]);
    assert!(!exec_del_missing.status.success());

    assert_ok(
        &run_arks(root, &["ws", "remove", "w1", "--force"], &[]),
        "ws remove --force",
    );
    assert!(!w1_root.exists());

    // `op restore` refuses to overwrite the unsaved edit in a path it rewrites (#975);
    // put the lane's committed content back first.
    let restore_refused = run_arks(root, &["op", "restore", &before_op], &[]);
    assert!(!restore_refused.status.success());
    assert!(String::from_utf8_lossy(&restore_refused.stderr).contains("pkg-b/y"));
    assert_eq!(
        fs::read_to_string(root.join("pkg-b/y")).unwrap(),
        "unsaved local conflict
"
    );
    fs::write(
        root.join("pkg-b/y"),
        "2
",
    )
    .unwrap();

    // #870: op restore before lane existed cleans lanes, refs/arks/lanes/*, and lane leases!
    assert_ok(
        &run_arks(root, &["op", "restore", &before_op], &[]),
        "op restore",
    );
    let lanes_after: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["lane", "list", "--json"], &[]),
        "lane list after restore",
    ))
    .unwrap();
    assert_eq!(lanes_after.as_array().unwrap().len(), 0);
    let ref_after = run_arks(root, &["rev-parse", "--verify", "refs/arks/lanes/la"], &[]);
    assert!(!ref_after.status.success());
    let leases_after: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["lease", "list", "--intent-only", "--json"], &[]),
        "leases after restore",
    ))
    .unwrap();
    assert_eq!(leases_after.as_array().unwrap().len(), 0);
}

#[test]
fn issue_860_862_877_879_lane_commit_assign_split_reword_compose() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "init");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::create_dir_all(root.join("pkg-b")).unwrap();
    fs::write(root.join("pkg-a/x"), "1\n").unwrap();
    fs::write(root.join("pkg-b/y"), "1\n").unwrap();
    assert_ok(&run_arks(root, &["add", "-A"], &[]), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "init"], &[]), "commit");
    assert_ok(&run_arks(root, &["kinetic", "enable"], &[]), "enable");

    // #862: lane create -- lx accepts `--` end-of-options marker.
    assert_ok(
        &run_arks(root, &["lane", "create", "--", "lx"], &[]),
        "lane create -- lx",
    );

    // #877: lane assign refuses stealing from sibling lane unless --force, and blocks on live lease even with --force.
    assert_ok(&run_arks(root, &["lane", "create", "la"], &[]), "lane la");
    assert_ok(&run_arks(root, &["lane", "create", "lb"], &[]), "lane lb");
    fs::write(root.join("pkg-a/x"), "e1\n").unwrap();
    assert_ok(
        &run_arks(root, &["lane", "assign", "pkg-a/x", "--lane", "la"], &[]),
        "assign la",
    );
    let steal_refused = run_arks(root, &["lane", "assign", "pkg-a/x", "--lane", "lb"], &[]);
    assert!(!steal_refused.status.success());

    let forced: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            root,
            &[
                "lane", "assign", "pkg-a/x", "--lane", "lb", "--force", "--json",
            ],
            &[],
        ),
        "assign --force",
    ))
    .unwrap();
    assert_eq!(forced["previous_owners"], serde_json::json!(["la"]));

    // Lease blocks assign even with --force.
    assert_ok(
        &run_arks(
            root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "lb", "--holder", "b", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lb",
    );
    let leased_steal = run_arks(
        root,
        &["lane", "assign", "pkg-a/x", "--lane", "la", "--force"],
        &[],
    );
    assert!(!leased_steal.status.success());
    assert_ok(
        &run_arks(
            root,
            &["lease", "release", "--path", "pkg-a", "--holder", "b"],
            &[],
        ),
        "release lb",
    );
    assert_ok(
        &run_arks(
            root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease la",
    );
    assert_ok(
        &run_arks(
            root,
            &["lane", "assign", "pkg-a/x", "--lane", "la", "--force"],
            &[],
        ),
        "move back to la",
    );

    // #860: multiple -m join with \n\n, empty message rejected, GIT_AUTHOR_* honored, -F and --author work.
    let c_multi: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            root,
            &["lane", "commit", "la", "-m", "subj", "-m", "body", "--json"],
            &[],
        ),
        "multi -m",
    ))
    .unwrap();
    let multi_oid = c_multi["commit_oid"].as_str().unwrap();
    let multi_body = assert_ok(
        &run_arks(root, &["log", "-1", "--format=%B", multi_oid], &[]),
        "log multi",
    );
    assert!(multi_body.contains("subj\n\nbody"), "body={multi_body}");

    fs::write(root.join("pkg-a/x"), "e2\n").unwrap();
    let empty_err = run_arks(root, &["lane", "commit", "la", "-m", ""], &[]);
    assert!(!empty_err.status.success());

    let c_env: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            root,
            &["lane", "commit", "la", "-m", "envid", "--json"],
            &[
                ("GIT_AUTHOR_NAME", "envname"),
                ("GIT_AUTHOR_EMAIL", "env@example.invalid"),
                ("GIT_AUTHOR_DATE", "2001-01-01T00:00:00Z"),
            ],
        ),
        "env author",
    ))
    .unwrap();
    let env_oid = c_env["commit_oid"].as_str().unwrap();
    let env_meta = assert_ok(
        &run_arks(root, &["log", "-1", "--format=%an <%ae> %at", env_oid], &[]),
        "log env meta",
    );
    assert!(
        env_meta.contains("envname <env@example.invalid> 978307200"),
        "{env_meta}"
    );

    let msg_file = dir.path().join("m.txt");
    fs::write(&msg_file, "from file msg\n").unwrap();
    fs::write(root.join("pkg-a/x"), "e3\n").unwrap();
    let c_file: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            root,
            &[
                "lane",
                "commit",
                "la",
                "-F",
                msg_file.to_str().unwrap(),
                "--author",
                "Z <z@example.invalid>",
                "--json",
            ],
            &[],
        ),
        "lane commit -F --author",
    ))
    .unwrap();
    let file_oid = c_file["commit_oid"].as_str().unwrap();
    let file_meta = assert_ok(
        &run_arks(root, &["log", "-1", "--format=%an <%ae> %s", file_oid], &[]),
        "log file meta",
    );
    assert!(
        file_meta.contains("Z <z@example.invalid> from file msg"),
        "{file_meta}"
    );

    // #879: compose prints HEAD detach notice, history reword rejects empty & prints summary, split --paths rejects non-matching path.
    assert_ok(&run_arks(root, &["checkout", "-b", "b1"], &[]), "b1");
    fs::write(root.join("pkg-a/b1"), "b1\n").unwrap();
    assert_ok(&run_arks(root, &["add", "pkg-a/b1"], &[]), "add b1");
    assert_ok(&run_arks(root, &["commit", "-m", "b1"], &[]), "commit b1");
    assert_ok(&run_arks(root, &["checkout", "main"], &[]), "back main");
    assert_ok(&run_arks(root, &["checkout", "-b", "b2"], &[]), "b2");
    fs::write(root.join("pkg-b/b2"), "b2\n").unwrap();
    assert_ok(&run_arks(root, &["add", "pkg-b/b2"], &[]), "add b2");
    assert_ok(&run_arks(root, &["commit", "-m", "b2"], &[]), "commit b2");
    assert_ok(&run_arks(root, &["checkout", "main"], &[]), "back main 2");

    let comp_out = assert_ok(
        &run_arks(
            root,
            &["kinetic", "compose", "b1", "b2", "-m", "merged"],
            &[],
        ),
        "compose",
    );
    assert!(
        comp_out.contains("HEAD detached") && comp_out.contains("arks switch main"),
        "comp_out={comp_out}"
    );

    assert_ok(&run_arks(root, &["checkout", "main"], &[]), "reattach main");
    fs::write(root.join("pkg-b/y"), "2\n").unwrap();
    assert_ok(&run_arks(root, &["add", "pkg-b/y"], &[]), "add y");
    assert_ok(
        &run_arks(root, &["commit", "-m", "second"], &[]),
        "commit second",
    );

    let empty_reword = run_arks(root, &["history", "reword", "-m", ""], &[]);
    assert!(!empty_reword.status.success());
    let rew_ok = assert_ok(
        &run_arks(root, &["history", "reword", "-m", "rewritten"], &[]),
        "reword ok",
    );
    assert!(
        rew_ok.contains("Reworded") && rew_ok.contains("rewritten"),
        "rew_ok={rew_ok}"
    );

    let bad_split = run_arks(
        root,
        &["split", "--paths", "no/such", "-m", "a", "--second", "b"],
        &[],
    );
    assert!(!bad_split.status.success());
}

#[test]
fn issue_898_lane_refusal_wording_and_single_json_error() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "init");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
    assert_ok(&run_arks(root, &["add", "-A"], &[]), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "init"], &[]), "commit");
    assert_ok(&run_arks(root, &["kinetic", "enable"], &[]), "enable");
    assert_ok(&run_arks(root, &["lane", "create", "la"], &[]), "lane la");
    assert_ok(&run_arks(root, &["lane", "create", "lb"], &[]), "lane lb");
    fs::write(root.join("pkg-a/x"), "1\n2\n3\ne\n").unwrap();
    assert_ok(
        &run_arks(root, &["lane", "assign", "pkg-a/x", "--lane", "la"], &[]),
        "assign la",
    );

    // Text mode: the refusal names the real cause and never borrows the
    // conflict-expression parser wording.
    let refused = run_arks(root, &["lane", "assign", "pkg-a/x", "--lane", "lb"], &[]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("lane conflict: path `pkg-a/x` is already assigned to lane `la`"),
        "unexpected refusal text: {stderr}"
    );
    assert!(
        !stderr.contains("invalid conflict expression"),
        "parser wording leaked into a lane refusal: {stderr}"
    );
    assert!(refused.stdout.is_empty());

    // JSON mode: one envelope on stdout, nothing on stderr.
    let refused_json = run_arks(
        root,
        &["lane", "assign", "pkg-a/x", "--lane", "lb", "--json"],
        &[],
    );
    assert!(!refused_json.status.success());
    assert_eq!(refused_json.status.code(), refused.status.code());
    let env: serde_json::Value =
        serde_json::from_slice(&refused_json.stdout).expect("stdout is one JSON document");
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "conflict");
    assert!(
        !env["error"]["message"]
            .as_str()
            .unwrap()
            .contains("invalid conflict expression")
    );
    assert!(
        refused_json.stderr.is_empty(),
        "--json error duplicated on stderr: {}",
        String::from_utf8_lossy(&refused_json.stderr)
    );

    // The same contract holds for an unrelated failure class.
    let missing = run_arks(root, &["lane", "status", "nolane", "--json"], &[]);
    assert!(!missing.status.success());
    let env: serde_json::Value =
        serde_json::from_slice(&missing.stdout).expect("stdout is one JSON document");
    assert_eq!(env["error"]["code"], "not_found");
    assert!(
        missing.stderr.is_empty(),
        "--json error duplicated on stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );

    // Without --json the text diagnostic still reaches stderr.
    let missing_text = run_arks(root, &["lane", "status", "nolane"], &[]);
    assert!(!missing_text.status.success());
    assert!(String::from_utf8_lossy(&missing_text.stderr).contains("not found: lane `nolane`"));
}
