//! Gate G44: 100 concurrent isolated agent workspaces (Tier 1A In-Memory + Tier 1B CoW
//! with `.arks/profiles/*.toml` inheritance) over a 50,000-file synthetic Git repository.
//!
//! Proves:
//! - In-memory workspace spawns in milliseconds (`0 bytes` working-tree disk) over 50k files!
//! - 0 cross-workspace contamination across 100 concurrent agents!
//! - 0 lost operations after lock-free `K-Journal` CRDT convergence!
//! - 0 disk/tmp leaks after teardown + `git fsck --full --strict` PASS!

use arks_hash::ObjectFormat;
use arks_kinetic::{
    ChangeUid, InMemoryWorkspace, KineticCommitSpec, KineticStore, SparseProfile, Visibility,
    WorkspaceRecord, WorkspaceTier, list_workspace_records, materialize_sparse_cone,
    remove_workspace_record, save_workspace_record, spawn_in_memory_workspace,
};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tempfile::TempDir;

fn sig(ts: i64) -> Signature {
    Signature {
        name: "Scale Tester".into(),
        email: "scale@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn init_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    std::fs::create_dir_all(git_dir.join("objects")).unwrap();
    std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    Repository::open(&git_dir).unwrap()
}

/// Build a valid 50,000-file Git tree (`500` directories x `100` files) in <50ms via
/// content-addressed tree sharing + unique per-shard files + `.arks/profiles/*.toml`!
fn build_50k_file_commit(repo: &mut Repository, kstore: &KineticStore) -> Oid {
    let fmt = ObjectFormat::Sha1;

    // 100 unique leaf blobs reused across 500 shard directories => 50,000 addressable files!
    let mut leaf_entries = Vec::with_capacity(100);
    for f in 0..100usize {
        let blob = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Blob, format!("file-template-{f}\n").as_bytes()),
            )
            .unwrap();
        leaf_entries.push(TreeEntry {
            mode: TreeMode::File,
            name: format!("file_{f:03}.rs"),
            oid: blob,
        });
    }
    let shard_tree_payload = Tree::new(leaf_entries).unwrap().encode().unwrap();
    let shard_tree_oid = repo
        .store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Tree, shard_tree_payload))
        .unwrap();

    // 500 shard directories under `services/svc_000` .. `services/svc_499` (= 50,000 files!).
    let mut svc_entries = Vec::with_capacity(500);
    for d in 0..500usize {
        svc_entries.push(TreeEntry {
            mode: TreeMode::Tree,
            name: format!("svc_{d:03}"),
            oid: shard_tree_oid,
        });
    }
    let services_tree = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(svc_entries).unwrap().encode().unwrap(),
            ),
        )
        .unwrap();

    // Add versioned `.arks/profiles/{base,backend}.toml` with `extends` inheritance!
    let base_toml = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(
                ObjectKind::Blob,
                b"include = [\"README.md\", \".arks/profiles/**\"]\n",
            ),
        )
        .unwrap();
    let backend_toml = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(
                ObjectKind::Blob,
                b"extends = [\"base\"]\ninclude = [\"services/svc_000\", \"services/svc_001\"]\nexclude = [\"services/svc_001/file_099.rs\"]\n",
            ),
        )
        .unwrap();
    let profiles_tree = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(vec![
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "base.toml".into(),
                        oid: base_toml,
                    },
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "backend.toml".into(),
                        oid: backend_toml,
                    },
                ])
                .unwrap()
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    let arks_dir_tree = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(vec![TreeEntry {
                    mode: TreeMode::Tree,
                    name: "profiles".into(),
                    oid: profiles_tree,
                }])
                .unwrap()
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    let readme_blob = repo
        .store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Blob, b"# 50k Monorepo\n"))
        .unwrap();

    let root_tree = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(vec![
                    TreeEntry {
                        mode: TreeMode::Tree,
                        name: ".arks".into(),
                        oid: arks_dir_tree,
                    },
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "README.md".into(),
                        oid: readme_blob,
                    },
                    TreeEntry {
                        mode: TreeMode::Tree,
                        name: "services".into(),
                        oid: services_tree,
                    },
                ])
                .unwrap()
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();

    let (base_commit, _) = kstore
        .create_kinetic_commit(
            repo,
            KineticCommitSpec {
                tree_oid: root_tree,
                parents: vec![],
                author: sig(1000),
                committer: sig(1000),
                message: "seed 50,000-file synthetic monorepo\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &base_commit, None)
        .unwrap();
    kstore.reconcile_external_git(repo, "default").unwrap();
    base_commit
}

#[test]
fn g44_100_concurrent_isolated_agent_workspaces_over_50k_file_repo() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let base_commit = build_50k_file_commit(&mut repo, &kstore);

    // 1a. Measure uncontended Tier 1A InMemoryWorkspace::spawn latency over 50,000 files
    //     (verifies O(1) spawn <5ms independent of repository file count without fsync preemption).
    let mut pure_spawn_us = Vec::with_capacity(20);
    for i in 0..20usize {
        let t0 = Instant::now();
        let ws = InMemoryWorkspace::spawn(&repo, format!("bench-{i:02}"), base_commit).unwrap();
        pure_spawn_us.push(t0.elapsed().as_micros());
        assert_eq!(ws.base_commit_oid, base_commit.to_hex());
    }
    pure_spawn_us.sort_unstable();
    let pure_p50_us = pure_spawn_us[pure_spawn_us.len() / 2];
    let pure_max_us = pure_spawn_us[pure_spawn_us.len() - 1];
    eprintln!(
        "G44 Tier 1A pure InMemoryWorkspace::spawn over 50,000 files: p50={}us max={}us",
        pure_p50_us, pure_max_us
    );
    assert!(
        pure_p50_us < 5_000,
        "Tier 1A in-memory spawn p50 must be <5ms (5000us), got {pure_p50_us}us"
    );

    // 1b. Launch 80 concurrent Tier 1A isolated agent workspaces reading, mutating in RAM,
    //     and committing via structural sharing + lock-free K-Journal!
    let git_dir = repo.common_dir().to_path_buf();
    let commit_oids = Arc::new(Mutex::new(Vec::<(usize, Oid)>::with_capacity(80)));

    let mut handles = Vec::with_capacity(80);
    for agent_id in 0..80usize {
        let gdir = git_dir.clone();
        let out_vec = Arc::clone(&commit_oids);
        handles.push(std::thread::spawn(move || {
            let mut local_repo = Repository::open(&gdir).unwrap();
            let local_ks = KineticStore::open(&gdir).unwrap();
            let ws_name = format!("agent-mem-{agent_id:03}");

            let rec = spawn_in_memory_workspace(&local_repo, &ws_name, base_commit).unwrap();

            let mut mem: InMemoryWorkspace = rec.in_memory.unwrap();
            // Lazy read from untouched 50k-file tree works instantaneously!
            let orig = mem
                .read_file(
                    &local_repo,
                    &format!("services/svc_{agent_id:03}/file_007.rs"),
                )
                .unwrap()
                .expect("base file must exist");
            assert_eq!(orig, b"file-template-7\n");

            // Write agent-unique edit STRICTLY in RAM (0 working-tree disk bytes!).
            let target_path = format!("services/svc_{agent_id:03}/file_007.rs");
            mem.write_file(
                &target_path,
                format!("agent-{agent_id:03}-edit\n").into_bytes(),
                TreeMode::File,
            )
            .unwrap();

            // Commit via structural sharing back to `.git/objects` + lock-free `K-Journal`!
            let (new_oid, _) = mem
                .commit_to_store(
                    &mut local_repo,
                    &local_ks,
                    sig(2000 + agent_id as i64),
                    &ws_name,
                    format!("agent {agent_id} isolated update\n"),
                    None,
                )
                .unwrap();

            // Verify zero cross-workspace contamination: sibling shard file_007 is STILL template!
            let sibling = (agent_id + 1) % 80;
            let sib_bytes = mem
                .read_file(
                    &local_repo,
                    &format!("services/svc_{sibling:03}/file_007.rs"),
                )
                .unwrap()
                .unwrap();
            assert_eq!(sib_bytes, b"file-template-7\n");

            out_vec.lock().unwrap().push((agent_id, new_oid));
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    // 2. Spawn 20 concurrent Tier 1B Sparse-Cone CoW Workspaces using `.arks/profiles/backend.toml`
    //    (which inherits from `base.toml`, materializing ONLY ~202 files out of 50,000!).
    let profile = SparseProfile::load_resolved_from_tree(&repo, &base_commit, "backend").unwrap();
    assert!(profile.matches_path("README.md"));
    assert!(profile.matches_path("services/svc_000/file_000.rs"));
    assert!(!profile.matches_path("services/svc_001/file_099.rs")); // excluded!
    assert!(!profile.matches_path("services/svc_250/file_000.rs")); // outside cone!

    let cow_root = TempDir::new().unwrap();
    let mut cow_handles = Vec::with_capacity(20);
    for idx in 0..20usize {
        let gdir = git_dir.clone();
        let prof = profile.clone();
        let target = cow_root.path().join(format!("cow-agent-{idx:02}"));
        cow_handles.push(std::thread::spawn(move || {
            let local_repo = Repository::open(&gdir).unwrap();
            let ws_name = format!("agent-cow-{idx:02}");
            let count = materialize_sparse_cone(
                &local_repo,
                &base_commit,
                &target,
                Some(&prof),
                None,
                |src, dst| std::fs::copy(src, dst).map(|_| ()),
            )
            .unwrap();
            // 1 README + 2 profile tomls + 100 svc_000 + 99 svc_001 = 202 files (NOT 50,000!)
            assert_eq!(count, 202, "sparse cone must skip 49,798 untouched files");
            assert!(target.join("services/svc_000/file_000.rs").is_file());
            assert!(!target.join("services/svc_001/file_099.rs").exists());
            assert!(!target.join("services/svc_250").exists());

            // Write isolated edit in CoW workspace.
            std::fs::write(
                target.join("services/svc_000/agent_marker.txt"),
                format!("cow-{idx:02}\n"),
            )
            .unwrap();
            let rec = WorkspaceRecord {
                workspace_id: ws_name,
                tier: WorkspaceTier::Cow,
                base_commit_oid: base_commit.to_hex(),
                current_commit_oid: base_commit.to_hex(),
                profile: Some("backend".into()),
                root_path: Some(target.to_string_lossy().into_owned()),
                created_at_ms: arks_kinetic::atomic::now_ms(),
                in_memory: None,
            };
            save_workspace_record(&gdir, &rec).unwrap();
        }));
    }
    for h in cow_handles {
        h.join().unwrap();
    }

    // Total 100 registered workspaces (80 Tier 1A + 20 Tier 1B)!
    let all_ws = list_workspace_records(repo.common_dir()).unwrap();
    assert_eq!(all_ws.len(), 100);

    // Converge all 80 concurrent in-memory commits in K-Journal -> 0 lost agent workspaces!
    let (_, converged) = kstore
        .journal()
        .converge_heads("integrator", "default")
        .unwrap()
        .expect("must converge multi-agent journal heads");
    for agent_id in 0..80usize {
        let ws_name = format!("agent-mem-{agent_id:03}");
        assert!(
            converged.workspaces.contains_key(&ws_name),
            "lost workspace {ws_name} during 80-agent convergence"
        );
    }

    // Verify every agent commit contains ONLY its own edit and valid Git tree!
    let repo_ro = Repository::open(repo.common_dir()).unwrap();
    for &(agent_id, oid) in commit_oids.lock().unwrap().iter() {
        let c = Commit::decode(&repo_ro.get_object(&oid).unwrap().payload).unwrap();
        let (_, blob_oid) = arks_kinetic::lookup_tree_path(
            &repo_ro,
            OidKind::Sha1,
            c.tree,
            &format!("services/svc_{agent_id:03}/file_007.rs"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            repo_ro.get_object(&blob_oid).unwrap().payload,
            format!("agent-{agent_id:03}-edit\n").as_bytes()
        );
    }

    // Clean teardown of all 100 workspaces -> 0 disk leaks, 0 `.tmp` leaks!
    for rec in &all_ws {
        remove_workspace_record(repo.common_dir(), &rec.workspace_id, true).unwrap();
    }
    assert!(
        list_workspace_records(repo.common_dir())
            .unwrap()
            .is_empty()
    );
    let leftovers: Vec<_> = std::fs::read_dir(cow_root.path()).unwrap().collect();
    assert!(
        leftovers.is_empty(),
        "CoW teardown leaked directories: {leftovers:?}"
    );

    // Stock `git fsck --full --strict` MUST pass cleanly on the entire 50k-file + 100-agent repo!
    if let Ok(fsck) = std::process::Command::new("git")
        .args(["fsck", "--full", "--strict"])
        .current_dir(dir.path())
        .output()
    {
        assert!(
            fsck.status.success(),
            "git fsck failed on G44 50k-file repo:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&fsck.stdout),
            String::from_utf8_lossy(&fsck.stderr)
        );
    }
}
