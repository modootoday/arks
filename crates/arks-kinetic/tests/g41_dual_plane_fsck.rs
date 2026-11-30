//! Gate G41: Dual-Plane `.git` + `.git/arks/kinetic/` purity, Clean Git Materialization
//! Projection (zero `.jjconflict-*` dirs), push conflict fence, external `git`
//! reconciliation, and 1,000-op randomized interleave verified by `git fsck --full --strict`.

use arks_hash::ObjectFormat;
use arks_kinetic::{
    ChangeUid, ConflictExpr, KineticCommitSpec, KineticError, KineticStore, MutationCause,
    ResolverRegistry, SameChangePolicy, Visibility, extract_change_id_trailer,
    merge_trees_algebraic, upsert_change_id_trailer,
};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn sig(ts: i64) -> Signature {
    Signature {
        name: "Kinetic Tester".into(),
        email: "kinetic@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn init_bare_or_work_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    std::fs::create_dir_all(git_dir.join("objects")).unwrap();
    std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    std::fs::create_dir_all(git_dir.join("refs/tags")).unwrap();
    std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    std::fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    Repository::open(&git_dir).unwrap()
}

fn put_blob(repo: &mut Repository, content: &[u8]) -> Oid {
    let fmt = repo.object_format();
    repo.store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Blob, content))
        .unwrap()
}

fn put_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
    let fmt = repo.object_format();
    let tree = Tree::new(entries).unwrap();
    let payload = tree.encode().unwrap();
    repo.store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Tree, payload))
        .unwrap()
}

fn assert_no_jjconflict_in_tree(repo: &Repository, tree_oid: &Oid) {
    let raw = repo.get_object(tree_oid).unwrap();
    let tree = Tree::decode(&raw.payload, OidKind::Sha1).unwrap();
    for entry in tree.entries {
        assert!(
            !entry.name.starts_with(".jjconflict"),
            "FORBIDDEN synthetic conflict dir leaked into Git tree: {}",
            entry.name
        );
        if entry.mode.is_tree() {
            assert_no_jjconflict_in_tree(repo, &entry.oid);
        }
    }
}

fn run_stock_git(dir: &Path, args: &[&str]) -> Option<std::process::Output> {
    Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Stock Git")
        .env("GIT_AUTHOR_EMAIL", "stock@example.com")
        .env("GIT_COMMITTER_NAME", "Stock Git")
        .env("GIT_COMMITTER_EMAIL", "stock@example.com")
        .output()
        .ok()
}

#[test]
fn change_uid_roundtrip_prefix_and_trailer_idempotency() {
    let u1 = ChangeUid::generate();
    let u2 = ChangeUid::generate();
    assert_ne!(u1, u2);
    let b32 = u1.to_base32();
    assert_eq!(b32.len(), 26);
    assert_eq!(ChangeUid::parse_base32(&b32).unwrap(), u1);
    assert_eq!(
        ChangeUid::parse_base32(&format!("k-{}", b32.to_uppercase())).unwrap(),
        u1
    );
    assert!(u1.matches_prefix(&u1.short(8)));

    let msg = "feat: add kinetic store\n\nBody text.\n";
    let with_trailer = upsert_change_id_trailer(msg, u1);
    assert_eq!(extract_change_id_trailer(&with_trailer), Some(u1));
    // Idempotent upsert must not duplicate trailer.
    let again = upsert_change_id_trailer(&with_trailer, u1);
    assert_eq!(again, with_trailer);
    // Updating existing trailer replaces value cleanly.
    let updated = upsert_change_id_trailer(&with_trailer, u2);
    assert_eq!(extract_change_id_trailer(&updated), Some(u2));
    assert_eq!(updated.matches("Arks-Change-Id:").count(), 1);
}

#[test]
fn clean_git_projection_and_push_conflict_fence_pass_git_fsck() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_bare_or_work_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    // Base commit A
    let b_base = put_blob(&mut repo, b"line1\nshared\nline3\n");
    let t_base = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "app.txt".into(),
            oid: b_base,
        }],
    );
    let (c_base, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t_base,
                parents: vec![],
                author: sig(1000),
                committer: sig(1000),
                message: "base\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();

    // Side B modifies line 2 -> "ours"
    let b_ours = put_blob(&mut repo, b"line1\nours\nline3\n");
    let t_ours = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "app.txt".into(),
            oid: b_ours,
        }],
    );
    let uid_ours = ChangeUid::generate();
    let (c_ours, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t_ours,
                parents: vec![c_base],
                author: sig(1001),
                committer: sig(1001),
                message: "ours edit\n".into(),
                change_uid: uid_ours,
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();

    // Side C modifies line 2 -> "theirs"
    let b_theirs = put_blob(&mut repo, b"line1\ntheirs\nline3\n");
    let t_theirs = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "app.txt".into(),
            oid: b_theirs,
        }],
    );
    let (c_theirs, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t_theirs,
                parents: vec![c_base],
                author: sig(1002),
                committer: sig(1002),
                message: "theirs edit\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();

    // Non-modal algebraic rebase of c_ours onto c_theirs produces a conflicted commit
    // that is STILL 100% valid Git with diff3 markers and ZERO `.jjconflict-*` dirs!
    let (c_rebased, env_rebased, outcome) = kstore
        .rebase_commit_algebraic(
            &mut repo,
            &c_ours,
            &c_base,
            &c_theirs,
            "tester",
            MutationCause::Rebase,
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
            true,
        )
        .unwrap();

    assert_eq!(env_rebased.change_uid, uid_ours);
    assert!(env_rebased.has_conflicts());
    assert!(outcome.conflict_manifest.is_some());
    assert_no_jjconflict_in_tree(&repo, &outcome.git_tree_oid);

    // Verify materialized blob carries standard diff3 conflict markers.
    let tree_raw = repo.get_object(&outcome.git_tree_oid).unwrap();
    let tree = Tree::decode(&tree_raw.payload, OidKind::Sha1).unwrap();
    assert_eq!(tree.entries.len(), 1);
    assert_eq!(tree.entries[0].name, "app.txt");
    let blob_text =
        String::from_utf8(repo.get_object(&tree.entries[0].oid).unwrap().payload).unwrap();
    assert!(blob_text.contains("<<<<<<< ours"));
    assert!(blob_text.contains("||||||| base"));
    assert!(blob_text.contains("======="));
    assert!(blob_text.contains(">>>>>>> theirs"));

    // Push safety fence MUST refuse pushing conflicted commits by default.
    let fence_err = kstore.push_fence_check(&[c_rebased], false).unwrap_err();
    assert!(matches!(
        fence_err,
        KineticError::PushConflictFence { count: 1, .. }
    ));
    assert!(kstore.push_fence_check(&[c_rebased], true).is_ok());

    // Update refs/heads/main and verify stock `git fsck --full --strict` passes 100%.
    repo.refs_mut()
        .update("refs/heads/main", &c_rebased, None)
        .unwrap();
    if let Some(out) = run_stock_git(dir.path(), &["fsck", "--full", "--strict"]) {
        assert!(
            out.status.success(),
            "stock git fsck failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn g41_randomized_1000_interleaved_kinetic_and_git_ops_fsck_clean() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_bare_or_work_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let resolvers = ResolverRegistry::default();

    // Seed initial commit on main.
    let init_blob = put_blob(&mut repo, b"a\nb\nc\nd\n");
    let init_tree = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "f0.txt".into(),
            oid: init_blob,
        }],
    );
    let (mut tip, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: init_tree,
                parents: vec![],
                author: sig(1_700_000_000),
                committer: sig(1_700_000_000),
                message: "seed\n".into(),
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
        .update("refs/heads/main", &tip, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    // Deterministic LCG PRNG for 1,000 interleaved dual-plane operations.
    let mut state: u64 = 0x5EED_C0DE_2026_1129;
    let mut next_u64 = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        state
    };

    let mut history: Vec<Oid> = vec![tip];
    let mut uids: Vec<ChangeUid> = vec![ChangeUid::generate()];
    let mut conflict_commits = 0usize;
    let mut external_git_ops = 0usize;

    for step in 0..1000usize {
        let choice = next_u64() % 10;
        if choice < 5 {
            // Kinetic commit (creating/modifying files across subdirs).
            let file_idx = (next_u64() % 4) as usize;
            let body = format!("a\nstep-{step}\nc\nval-{}\n", next_u64() % 7);
            let blob = put_blob(&mut repo, body.as_bytes());
            let sub_tree = put_tree(
                &mut repo,
                vec![TreeEntry {
                    mode: TreeMode::File,
                    name: format!("sub-{file_idx}.txt"),
                    oid: blob,
                }],
            );
            let root_tree = put_tree(
                &mut repo,
                vec![
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "f0.txt".into(),
                        oid: blob,
                    },
                    TreeEntry {
                        mode: TreeMode::Tree,
                        name: "pkg".into(),
                        oid: sub_tree,
                    },
                ],
            );
            let parent = history[(next_u64() as usize) % history.len().clamp(1, 8)];
            let uid = ChangeUid::generate();
            let (new_oid, env) = kstore
                .create_kinetic_commit(
                    &mut repo,
                    KineticCommitSpec {
                        tree_oid: root_tree,
                        parents: vec![parent],
                        author: sig(1_700_000_000 + step as i64),
                        committer: sig(1_700_000_000 + step as i64),
                        message: format!("kinetic step {step}\n"),
                        change_uid: uid,
                        predecessors: vec![],
                        conflict_manifest: None,
                        provenance: None,
                        visibility: Visibility::Draft,
                        emit_change_id_trailer: true,
                    },
                )
                .unwrap();
            assert_no_jjconflict_in_tree(&repo, &root_tree);
            let (heads, mut view) = kstore.journal().current_view().unwrap();
            view.record_change_commit(&env.change_uid.to_base32(), &new_oid.to_hex(), None);
            let branch = format!("refs/heads/lane-{}", step % 4);
            repo.refs_mut().update(&branch, &new_oid, None).unwrap();
            view.refs
                .insert(branch, arks_kinetic::RefState::resolved(new_oid.to_hex()));
            kstore
                .journal()
                .commit_op(
                    heads,
                    &view,
                    "agent-swarm",
                    "default",
                    vec!["arks".into(), "draft".into()],
                    format!("step {step}"),
                )
                .unwrap();
            tip = new_oid;
            history.push(new_oid);
            uids.push(uid);
        } else if choice < 8 && history.len() >= 3 {
            // Non-modal algebraic rebase (frequently induces conflicts!).
            let idx = history.len() - 1;
            let commit_oid = history[idx];
            let commit_obj =
                Commit::decode(&repo.get_object(&commit_oid).unwrap().payload).unwrap();
            let old_base = commit_obj.parents.first().copied().unwrap_or(history[0]);
            let new_base = history[(next_u64() as usize) % history.len()];
            if old_base != new_base && commit_oid != new_base {
                let (rebased, env, outcome) = kstore
                    .rebase_commit_algebraic(
                        &mut repo,
                        &commit_oid,
                        &old_base,
                        &new_base,
                        "agent-rebaser",
                        MutationCause::Rebase,
                        SameChangePolicy::Accept,
                        &resolvers,
                        true,
                    )
                    .unwrap();
                assert_no_jjconflict_in_tree(&repo, &outcome.git_tree_oid);
                if env.has_conflicts() {
                    conflict_commits += 1;
                }
                repo.refs_mut()
                    .update("refs/heads/rebased", &rebased, None)
                    .unwrap();
                history.push(rebased);
            }
        } else if choice == 8 {
            // External stock-Git ref update + Kinetic reconciliation.
            let target = history[(next_u64() as usize) % history.len()];
            let refname = format!("refs/heads/ext-{}", step % 3);
            if let Some(out) =
                run_stock_git(dir.path(), &["update-ref", &refname, &target.to_hex()])
            {
                assert!(out.status.success(), "git update-ref failed");
                external_git_ops += 1;
            } else {
                repo.refs_mut().update(&refname, &target, None).unwrap();
            }
            kstore.reconcile_external_git(&repo, "default").unwrap();
        } else {
            // Algebraic tree merge smoke + journal GC every ~100 steps.
            let a = history[0];
            let b = history[(next_u64() as usize) % history.len()];
            let c = history[(next_u64() as usize) % history.len()];
            let ea = kstore.commit_tree_expr(&repo, &a).unwrap();
            let eb = kstore.commit_tree_expr(&repo, &b).unwrap();
            let ec = kstore.commit_tree_expr(&repo, &c).unwrap();
            let merged = ConflictExpr::merge(&ea, &eb, &ec);
            let out = merge_trees_algebraic(
                repo.store_mut(),
                ObjectFormat::Sha1,
                &merged,
                SameChangePolicy::Accept,
                &resolvers,
            )
            .unwrap();
            assert_no_jjconflict_in_tree(&repo, &out.git_tree_oid);
            if step % 100 == 99 {
                let _ = kstore.journal().gc_journal(64).unwrap();
            }
        }
    }

    assert!(
        conflict_commits > 0,
        "expected randomized stress to exercise conflicted rebases"
    );
    // Final authoritative stock `git fsck --full --strict` verification.
    if let Some(out) = run_stock_git(dir.path(), &["fsck", "--full", "--strict"]) {
        assert!(
            out.status.success(),
            "git fsck failed after 1,000 dual-plane ops (conflicts={conflict_commits}, ext={external_git_ops}):\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = (tip, uids, external_git_ops);
}
