//! Gate `G46`: K-Forge `arks-kinetic-v1`, Commit Fabric Zero-Loss Crash Recovery,
//! 32-Agent Concurrent Atomic `push --onto` Contention, and Native Stacked PR + `arks sl --live`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.2, §8.3;
//! `.spec/plan/20261129160000-arks-v2-zero-convergence-implementation.plan.md` Wave 4.

use arks_kinetic::{ChangeUid, KineticCommitSpec, KineticStore, Visibility};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_protocol::{
    KineticV1Request, decode_kinetic_v1_response, encode_kinetic_v1_request,
    parse_kinetic_v1_capability,
};
use arks_remote::{PushOntoClientRequest, build_pack_for_commits, encode_pack_b64, push_onto_http};
use arks_repo::Repository;
use arks_server::{
    ServeHttpOptions, handle_v2_request, init_bare_repo, spawn_loopback_with_opts,
    v2_capability_lines, web_ui_page_handler,
};
use arks_store::ObjectStore;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier};
use std::thread;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(arks_bin())
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "arks")
        .env("GIT_AUTHOR_NAME", "G46 Agent")
        .env("GIT_AUTHOR_EMAIL", "g46@example.invalid")
        .env("GIT_COMMITTER_NAME", "G46 Agent")
        .env("GIT_COMMITTER_EMAIL", "g46@example.invalid")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn run_arks_ok(cwd: &Path, args: &[&str]) -> String {
    let out = run_arks(cwd, args);
    assert!(
        out.status.success(),
        "arks {:?} failed:\nstdout:\n{}\nstderr:\n{}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn test_sig(name: &str, ts: i64) -> Signature {
    Signature {
        name: name.to_string(),
        email: format!("{name}@example.invalid"),
        timestamp: ts,
        timezone: "+0000".to_string(),
    }
}

fn seed_bare_repo(bare_dir: &Path) -> Oid {
    let mut repo = Repository::open(bare_dir).expect("open bare");
    let fmt = repo.object_format();
    let readme_oid = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(ObjectKind::Blob, b"# Kinetic G46\n".to_vec()),
        )
        .expect("put readme");
    let shared_oid = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(ObjectKind::Blob, b"line1\nshared_base\nline3\n".to_vec()),
        )
        .expect("put shared");
    let tree = Tree {
        entries: vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "README.md".into(),
                oid: readme_oid,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "shared.txt".into(),
                oid: shared_oid,
            },
        ],
    };
    let tree_oid = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(ObjectKind::Tree, tree.encode().expect("encode tree")),
        )
        .expect("put tree");
    let kstore = KineticStore::open(repo.common_dir()).expect("open kstore");
    let (commit_oid, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid,
                parents: Vec::new(),
                author: test_sig("seed", 1_700_000_000),
                committer: test_sig("seed", 1_700_000_000),
                message: "initial seed commit\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: Vec::new(),
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: true,
            },
        )
        .expect("seed commit");
    repo.refs_mut()
        .update("refs/heads/main", &commit_oid, None)
        .expect("set main");
    commit_oid
}

#[test]
fn g46_32_concurrent_agents_push_onto_zero_rejects_and_conflict_fence() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bare = init_bare_repo(tmp.path(), "swarm", "G46 push-onto swarm repo").expect("init bare");
    let base_oid = seed_bare_repo(&bare);

    let opts = ServeHttpOptions {
        pages: Some(web_ui_page_handler(&bare)),
        ..Default::default()
    };
    let (addr, stop, handle) =
        spawn_loopback_with_opts(bare.clone(), opts).expect("spawn loopback");
    let remote_url = format!("http://{addr}");

    // 32 concurrent agents each build an isolated commit atop `base_oid` editing their own file,
    // synchronize at a barrier, and fire `push --onto main` simultaneously.
    const AGENTS: usize = 32;
    let barrier = Arc::new(Barrier::new(AGENTS));
    let mut workers = Vec::with_capacity(AGENTS);

    for idx in 0..AGENTS {
        let b = barrier.clone();
        let url = remote_url.clone();
        let agent_root = tmp.path().join(format!("agent_{idx:02}"));
        fs::create_dir_all(&agent_root).expect("mkdir agent");
        workers.push(thread::spawn(move || {
            // Prepare isolated local repo cloned from live server via native `arks clone`.
            run_arks_ok(&agent_root, &["clone", &url, "repo"]);
            let repo_dir = agent_root.join("repo");
            let mut repo = Repository::open(repo_dir.join(".git")).expect("open agent repo");
            let kstore = KineticStore::open(repo.common_dir()).expect("open agent kstore");

            // Build commit adding `agent_<idx>.txt` atop `base_oid`.
            let fmt = repo.object_format();
            let base_commit_raw = repo.get_object(&base_oid).expect("get base commit");
            let base_commit = Commit::decode(&base_commit_raw.payload).expect("decode base");
            let base_tree_raw = repo.get_object(&base_commit.tree).expect("get base tree");
            let mut entries = Tree::decode(&base_tree_raw.payload, repo.oid_kind())
                .expect("decode base tree")
                .entries;
            let file_name = format!("agent_{idx:02}.txt");
            let blob_oid = repo
                .store_mut()
                .put(
                    fmt,
                    &RawObject::new(
                        ObjectKind::Blob,
                        format!("output from concurrent agent {idx:02}\n").into_bytes(),
                    ),
                )
                .expect("put agent blob");
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: file_name,
                oid: blob_oid,
            });
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            let new_tree_oid = repo
                .store_mut()
                .put(
                    fmt,
                    &RawObject::new(
                        ObjectKind::Tree,
                        Tree { entries }.encode().expect("encode tree"),
                    ),
                )
                .expect("put agent tree");

            let uid = ChangeUid::generate();
            let (commit_oid, env) = kstore
                .create_kinetic_commit(
                    &mut repo,
                    KineticCommitSpec {
                        tree_oid: new_tree_oid,
                        parents: vec![base_oid],
                        author: test_sig(&format!("agent-{idx:02}"), 1_700_000_100 + idx as i64),
                        committer: test_sig(&format!("agent-{idx:02}"), 1_700_000_100 + idx as i64),
                        message: format!("feat(agent-{idx:02}): disjoint work\n"),
                        change_uid: uid,
                        predecessors: Vec::new(),
                        conflict_manifest: None,
                        provenance: None,
                        visibility: Visibility::Draft,
                        emit_change_id_trailer: true,
                    },
                )
                .expect("create agent commit");

            let pack = build_pack_for_commits(&repo, &[commit_oid], &[base_oid])
                .expect("build agent pack");
            let req = PushOntoClientRequest {
                target_ref: "main".into(),
                old_base_oid: Some(base_oid.to_hex()),
                commit_oids: vec![commit_oid.to_hex()],
                pack_b64: encode_pack_b64(&pack),
                envelopes: vec![env],
                actor: Some(format!("agent-{idx:02}")),
                allow_conflicts: false,
            };

            // Release all 32 agents at the exact same instant!
            b.wait();
            let (status, resp) = push_onto_http(&url, &req, None).expect("push_onto_http");
            assert_eq!(
                status, 200,
                "agent-{idx:02} expected HTTP 200 on first attempt, got {status}: {resp:?}"
            );
            assert!(resp.ok && resp.status == "landed");
            resp.new_tip.expect("new_tip")
        }));
    }

    let mut landed_tips = Vec::with_capacity(AGENTS);
    for w in workers {
        landed_tips.push(w.join().expect("worker join"));
    }
    assert_eq!(landed_tips.len(), AGENTS);

    // Verify final `refs/heads/main` contains ALL 32 agent files + README + shared.txt!
    let server_repo = Repository::open(&bare).expect("reopen bare");
    let final_main = server_repo
        .refs()
        .resolve("refs/heads/main")
        .expect("main ref");
    let final_commit = Commit::decode(&server_repo.get_object(&final_main).expect("c").payload)
        .expect("decode final");
    let final_tree = Tree::decode(
        &server_repo
            .get_object(&final_commit.tree)
            .expect("t")
            .payload,
        server_repo.oid_kind(),
    )
    .expect("decode final tree");
    let names: std::collections::BTreeSet<String> =
        final_tree.entries.iter().map(|e| e.name.clone()).collect();
    assert!(names.contains("README.md"));
    assert!(names.contains("shared.txt"));
    for idx in 0..AGENTS {
        assert!(
            names.contains(&format!("agent_{idx:02}.txt")),
            "missing agent_{idx:02}.txt in final converged tree"
        );
    }

    // Verify genuine conflict rejects fail-closed with HTTP 409 without mutating `main`:
    // First land an edit to `shared.txt` via CLI `arks push --onto main`.
    let dev_a = tmp.path().join("dev_a");
    run_arks_ok(tmp.path(), &["clone", &remote_url, "dev_a"]);
    fs::write(dev_a.join("shared.txt"), "line1\nedit_from_dev_a\nline3\n").expect("write a");
    run_arks_ok(&dev_a, &["add", "shared.txt"]);
    run_arks_ok(&dev_a, &["commit", "-m", "edit shared from dev A"]);
    let cli_out = run_arks_ok(&dev_a, &["push", "origin", "--onto", "main", "--json"]);
    let cli_json: serde_json::Value = serde_json::from_str(&cli_out).expect("push --onto json");
    assert_eq!(cli_json["ok"], true);
    let main_before_conflict = server_repo
        .refs()
        .resolve("refs/heads/main")
        .expect("main after dev A");

    // Now dev B (cloned from stale base before dev A) edits the SAME line in `shared.txt`!
    let dev_b = tmp.path().join("dev_b");
    run_arks_ok(tmp.path(), &["clone", &remote_url, "dev_b"]);
    run_arks_ok(&dev_b, &["reset", "--hard", &base_oid.to_hex()]);
    fs::write(dev_b.join("shared.txt"), "line1\nedit_from_dev_b\nline3\n").expect("write b");
    run_arks_ok(&dev_b, &["add", "shared.txt"]);
    run_arks_ok(
        &dev_b,
        &["commit", "-m", "conflicting edit shared from dev B"],
    );
    let conflict_out = run_arks(&dev_b, &["push", "origin", "--onto", "main", "--json"]);
    assert!(
        !conflict_out.status.success(),
        "conflicting push --onto MUST fail closed"
    );
    let conflict_stdout = String::from_utf8_lossy(&conflict_out.stdout);
    let conflict_json: serde_json::Value =
        serde_json::from_str(&conflict_stdout).expect("conflict json");
    assert_eq!(conflict_json["ok"], false);
    assert_eq!(conflict_json["status"], "conflict");
    assert!(
        conflict_json["conflicts"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|c| c["path"] == "shared.txt")),
        "structured conflict manifest must name shared.txt: {conflict_json}"
    );
    let main_after_conflict = server_repo
        .refs()
        .resolve("refs/heads/main")
        .expect("main unchanged");
    assert_eq!(
        main_before_conflict, main_after_conflict,
        "target ref MUST remain untouched on 409 conflict"
    );

    // Verify stock `git fsck --full --strict` passes on server bare repository if git is installed.
    if let Ok(fsck) = Command::new("git")
        .current_dir(&bare)
        .args(["fsck", "--full", "--strict"])
        .output()
    {
        assert!(
            fsck.status.success(),
            "git fsck failed on server bare repo:\n{}",
            String::from_utf8_lossy(&fsck.stderr)
        );
    }

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn g46_commit_fabric_crash_recovery_protocol_v2_and_stacked_pr_live_sl() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bare = init_bare_repo(tmp.path(), "fabric", "G46 fabric and stacks").expect("init bare");
    let _base_oid = seed_bare_repo(&bare);

    // 1. Verify Protocol v2 capability advertisement and `command=arks-kinetic-v1` handler.
    let caps = v2_capability_lines();
    let feats = parse_kinetic_v1_capability(&caps).expect("must advertise arks-kinetic-v1");
    assert!(feats.dag_segments && feats.envelopes && feats.fabric && feats.push_onto);

    let srv_repo = Repository::open(&bare).expect("open bare");
    let seg_req = encode_kinetic_v1_request(&KineticV1Request::DagSegments {
        max_segments: Some(16),
    })
    .expect("encode seg req");
    let seg_resp = handle_v2_request(&srv_repo, &seg_req, true).expect("handle dag-segments");
    let seg_lines = decode_kinetic_v1_response(&seg_resp).expect("decode seg resp");
    assert!(seg_lines.iter().any(|l| l.starts_with("commits=")));
    assert!(seg_lines.iter().any(|l| l.starts_with("segment=")));

    let info_req = encode_kinetic_v1_request(&KineticV1Request::PushOntoInfo {
        target_ref: "main".into(),
    })
    .expect("encode info req");
    let info_resp = handle_v2_request(&srv_repo, &info_req, true).expect("handle push-onto-info");
    let info_lines = decode_kinetic_v1_response(&info_resp).expect("decode info resp");
    assert!(info_lines.iter().any(|l| l == "target_ref=refs/heads/main"));
    assert!(
        info_lines
            .iter()
            .any(|l| l == "endpoint=/api/v1/kinetic/push-onto")
    );

    let opts = ServeHttpOptions {
        pages: Some(web_ui_page_handler(&bare)),
        ..Default::default()
    };
    let (addr, stop, handle) =
        spawn_loopback_with_opts(bare.clone(), opts).expect("spawn loopback");
    let remote_url = format!("http://{addr}");

    // 2. Verify stock `git -c protocol.version=2 clone` interoperates seamlessly with `arks-kinetic-v1`.
    if let Ok(git_clone) = Command::new("git")
        .current_dir(tmp.path())
        .args([
            "-c",
            "protocol.version=2",
            "clone",
            &remote_url,
            "stock_clone",
        ])
        .output()
    {
        assert!(
            git_clone.status.success(),
            "stock git v2 clone failed with arks-kinetic-v1 advertised:\n{}",
            String::from_utf8_lossy(&git_clone.stderr)
        );
        assert!(tmp.path().join("stock_clone/README.md").is_file());
    }

    // 3. Commit Fabric zero-loss crash recovery:
    // Developer creates an unpushed draft, mirrors it via `arks fabric sync`, then loses local disk!
    run_arks_ok(tmp.path(), &["clone", &remote_url, "laptop"]);
    let laptop = tmp.path().join("laptop");
    run_arks_ok(&laptop, &["kinetic", "enable"]);
    run_arks_ok(
        &laptop,
        &["draft", "-m", "WIP: unpushed crash-safe feature"],
    );
    fs::write(
        laptop.join("unpushed_draft.txt"),
        "precious unpushed agent work 42\n",
    )
    .expect("write draft");
    let sl_before = run_arks_ok(&laptop, &["sl", "--json"]);
    let sl_rows: Vec<serde_json::Value> = serde_json::from_str(&sl_before).expect("sl json");
    let draft_uid = sl_rows
        .iter()
        .find(|r| r["is_working_copy"] == true)
        .and_then(|r| r["change_uid"].as_str())
        .expect("draft change_uid")
        .to_string();

    let sync_out = run_arks_ok(&laptop, &["fabric", "sync", "--actor", "alice", "--json"]);
    let sync_json: serde_json::Value = serde_json::from_str(&sync_out).expect("sync json");
    assert_eq!(sync_json["ok"], true);
    assert!(sync_json["synced_changes"].as_u64().unwrap_or(0) >= 1);

    // Simulate total catastrophic local crash by deleting `laptop` completely!
    fs::remove_dir_all(&laptop).expect("simulate crash");
    assert!(!laptop.exists());

    // Recover the unpushed draft on a fresh machine using only the short ChangeUid!
    run_arks_ok(tmp.path(), &["clone", &remote_url, "recovered"]);
    let recovered = tmp.path().join("recovered");
    run_arks_ok(&recovered, &["kinetic", "enable"]);
    let short_uid = &draft_uid[..10];
    let rec_out = run_arks_ok(
        &recovered,
        &[
            "fabric",
            "recover",
            short_uid,
            "--actor",
            "alice",
            "--checkout",
            "--json",
        ],
    );
    let rec_json: serde_json::Value = serde_json::from_str(&rec_out).expect("recover json");
    assert_eq!(rec_json["ok"], true);
    assert_eq!(rec_json["change_uid"], draft_uid);
    assert_eq!(
        fs::read_to_string(recovered.join("unpushed_draft.txt")).expect("recovered file"),
        "precious unpushed agent work 42\n"
    );

    // 4. Native Stacked PR submission, `arks sl --live`, `/stacks` SSR, and bottom-land auto-retarget!
    run_arks_ok(tmp.path(), &["clone", &remote_url, "stacker"]);
    let stacker = tmp.path().join("stacker");
    run_arks_ok(&stacker, &["kinetic", "enable"]);

    fs::write(stacker.join("layer1.txt"), "layer 1\n").expect("l1");
    run_arks_ok(&stacker, &["add", "layer1.txt"]);
    run_arks_ok(&stacker, &["commit", "-m", "feat: stack layer 1"]);

    fs::write(stacker.join("layer2.txt"), "layer 2\n").expect("l2");
    run_arks_ok(&stacker, &["add", "layer2.txt"]);
    run_arks_ok(&stacker, &["commit", "-m", "feat: stack layer 2"]);

    let sub_out = run_arks_ok(&stacker, &["stack", "submit", "--trunk", "main", "--json"]);
    let sub_json: serde_json::Value = serde_json::from_str(&sub_out).expect("stack submit json");
    let items = sub_json["items"].as_array().expect("items");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["base_branch"], "main");
    assert_eq!(items[1]["base_branch"], items[0]["branch"]);
    let stack_id = sub_json["stack_id"].as_u64().expect("stack_id");

    // Verify `arks sl --live` overlays live PR numbers onto Smartlog!
    let live_sl = run_arks_ok(&stacker, &["sl", "--live"]);
    assert!(
        live_sl.contains("[PR #1 open]") && live_sl.contains("[PR #2 open]"),
        "arks sl --live must overlay live PR badges:\n{live_sl}"
    );

    // Verify `GET /stacks` renders strict-CSP HTML cleanly.
    let mut stacks_resp = ureq::get(&format!("{remote_url}/stacks"))
        .call()
        .expect("GET /stacks");
    assert_eq!(stacks_resp.status().as_u16(), 200);
    assert_eq!(
        stacks_resp
            .headers()
            .get("Content-Security-Policy")
            .and_then(|v| v.to_str().ok()),
        Some(arks_server::web::core::headers::WEB_UI_CSP)
    );
    let stacks_html = stacks_resp.body_mut().read_to_string().expect("html");
    assert!(stacks_html.contains("Kinetic Stacked Pull Requests"));
    assert!(stacks_html.contains("Land Bottom"));

    // Land bottom PR via API and verify PR #2 automatically retargets to `main`!
    let mut land_resp = ureq::post(&format!(
        "{remote_url}/api/v1/kinetic/stacks/{stack_id}/land-bottom"
    ))
    .send("{}")
    .expect("land-bottom");
    assert_eq!(land_resp.status().as_u16(), 200);
    let land_json: serde_json::Value =
        serde_json::from_str(&land_resp.body_mut().read_to_string().expect("land str"))
            .expect("land json");
    assert_eq!(land_json["ok"], true);
    assert_eq!(land_json["landed_pr"], 1);
    assert_eq!(land_json["retargeted_pr"], 2);
    assert_eq!(land_json["retargeted_base"], "main");

    // `arks stack sync` sees PR #1 merged and restacks layer 2 cleanly!
    let stack_sync_out = run_arks_ok(&stacker, &["stack", "sync", "--trunk", "main", "--json"]);
    let stack_sync_json: serde_json::Value =
        serde_json::from_str(&stack_sync_out).expect("stack sync json");
    assert_eq!(
        stack_sync_json["merged_change_uids"]
            .as_array()
            .map(|a| a.len()),
        Some(1)
    );

    if let Ok(fsck) = Command::new("git")
        .current_dir(&bare)
        .args(["fsck", "--full", "--strict"])
        .output()
    {
        assert!(
            fsck.status.success(),
            "git fsck failed on bare repo:\n{}",
            String::from_utf8_lossy(&fsck.stderr)
        );
    }

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}
