use super::*;
use crate::format::disable_kinetic_marker;
use arks_hash::ObjectFormat;
use arks_object::{Tree, TreeEntry, TreeMode};
use tempfile::TempDir;

fn init_temp_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    Repository::open(&git_dir).unwrap()
}

fn sig(ts: i64) -> Signature {
    Signature {
        name: "Tester".into(),
        email: "tester@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn put_single_file_tree(repo: &mut Repository, name: &str, content: &[u8]) -> Oid {
    let blob = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, content),
        )
        .unwrap();
    let tree_payload = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: name.into(),
        oid: blob,
    }])
    .unwrap()
    .encode()
    .unwrap();
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, tree_payload),
        )
        .unwrap()
}

fn put_raw_commit(repo: &mut Repository, tree: Oid, parents: Vec<Oid>, msg: &str, ts: i64) -> Oid {
    let payload = Commit {
        tree,
        parents,
        author: sig(ts),
        committer: sig(ts),
        gpgsig: None,
        message: msg.into(),
    }
    .encode()
    .unwrap();
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload),
        )
        .unwrap()
}

#[test]
fn open_readonly_respects_disabled_and_absent_without_disk_writes() {
    let dir = TempDir::new().unwrap();
    let repo = init_temp_repo(dir.path());
    assert!(
        KineticStore::open_readonly(repo.common_dir())
            .unwrap()
            .is_none()
    );
    assert!(!kinetic_root(repo.common_dir()).exists());

    let _ks = KineticStore::open(repo.common_dir()).unwrap();
    assert!(
        KineticStore::open_readonly(repo.common_dir())
            .unwrap()
            .is_some()
    );

    disable_kinetic_marker(repo.common_dir()).unwrap();
    assert!(
        KineticStore::open_readonly(repo.common_dir())
            .unwrap()
            .is_none()
    );
}

#[test]
fn pin_gc_tree_wraps_tree_in_synthetic_commit_and_unpin_all_clears_keep_refs() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let tree_oid = put_single_file_tree(&mut repo, "a.txt", b"hello\n");
    let pin_commit_oid = kstore.pin_gc_tree(&mut repo, &tree_oid).unwrap();
    assert_ne!(pin_commit_oid, tree_oid);

    let raw = repo.get_object(&pin_commit_oid).unwrap();
    assert_eq!(raw.kind, ObjectKind::Commit);
    let commit = Commit::decode(&raw.payload).unwrap();
    assert_eq!(commit.tree, tree_oid);
    assert!(commit.parents.is_empty());
    assert_eq!(commit.author.name, "arks-gc-pin");
    assert_eq!(commit.author.email, "gc@example.invalid");
    assert_eq!(commit.author.timestamp, 0);
    assert_eq!(
        commit.message,
        format!("arks-kinetic-gc-pin: tree {}\n", tree_oid.to_hex())
    );

    let keeps = repo.refs().list_refs(KEEP_REF_PREFIX).unwrap();
    assert_eq!(keeps.len(), 1);
    assert_eq!(keeps[0].1, pin_commit_oid);

    let removed = kstore.unpin_all_keep_refs(&mut repo).unwrap();
    assert_eq!(removed, 1);
    assert!(repo.refs().list_refs(KEEP_REF_PREFIX).unwrap().is_empty());
}

#[test]
fn create_kinetic_commit_signed_preserves_gpgsig() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let tree = put_single_file_tree(&mut repo, "signed.txt", b"ok\n");
    let armor = "-----BEGIN SSH SIGNATURE-----\nAAAA\n-----END SSH SIGNATURE-----\n".to_string();

    let (oid, env) = kstore
        .create_kinetic_commit_signed(
            &mut repo,
            KineticCommitSpec {
                tree_oid: tree,
                parents: vec![],
                author: sig(100),
                committer: sig(100),
                message: "signed commit\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
            Some(armor.clone()),
        )
        .unwrap();

    let decoded = Commit::decode(&repo.get_object(&oid).unwrap().payload).unwrap();
    assert_eq!(decoded.gpgsig, Some(armor));
    assert!(kstore.is_explicit_draft(&oid));
    assert_eq!(env.commit_oid, oid.to_hex());
}

#[test]
fn reconcile_external_git_skips_arks_and_stash_peels_tags_preserves_conflict_and_updates_ws() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let t1 = put_single_file_tree(&mut repo, "f.txt", b"v1\n");
    let c1 = put_raw_commit(&mut repo, t1, vec![], "c1\n", 10);
    let t2 = put_single_file_tree(&mut repo, "f.txt", b"v2\n");
    let c2 = put_raw_commit(&mut repo, t2, vec![c1], "c2\n", 20);
    let t3 = put_single_file_tree(&mut repo, "f.txt", b"v3\n");
    let c3 = put_raw_commit(&mut repo, t3, vec![c2], "c3\n", 30);

    // Annotated tag pointing to c1 + annotated tag pointing to a raw blob.
    let tag_commit_payload = format!(
        "object {}\ntype commit\ntag v1.0\ntagger T <t@e> 10 +0000\n\nrelease\n",
        c1.to_hex()
    );
    let tag_commit_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tag, tag_commit_payload.as_bytes()),
        )
        .unwrap();
    let blob_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"raw"),
        )
        .unwrap();
    let tag_blob_payload = format!(
        "object {}\ntype blob\ntag raw-blob\ntagger T <t@e> 10 +0000\n\nblob tag\n",
        blob_oid.to_hex()
    );
    let tag_blob_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tag, tag_blob_payload.as_bytes()),
        )
        .unwrap();

    repo.refs_mut()
        .update("refs/heads/main", &c1, None)
        .unwrap();
    repo.refs_mut()
        .update("refs/tags/v1.0", &tag_commit_oid, None)
        .unwrap();
    repo.refs_mut()
        .update("refs/tags/raw-blob", &tag_blob_oid, None)
        .unwrap();
    repo.refs_mut().update("refs/stash", &c1, None).unwrap();
    repo.refs_mut()
        .update("refs/arks/fabric/agent-1", &c1, None)
        .unwrap();
    kstore.pin_gc_keep_ref(&mut repo, &c1).unwrap();

    kstore.reconcile_external_git(&repo, "default").unwrap();
    let (_, view1) = kstore.journal().current_view().unwrap();
    assert!(!view1.refs.contains_key("refs/stash"));
    assert!(!view1.refs.contains_key("refs/arks/fabric/agent-1"));
    assert!(!view1.visible_heads.contains(&tag_commit_oid.to_hex()));
    assert!(!view1.visible_heads.contains(&tag_blob_oid.to_hex()));
    assert!(!view1.visible_heads.contains(&blob_oid.to_hex()));
    assert!(view1.visible_heads.contains(&c1.to_hex()));
    assert_eq!(
        view1
            .workspaces
            .get("default")
            .map(|w| w.commit_oid.as_str()),
        Some(c1.to_hex().as_str())
    );

    // Inject a RefState::Conflicted for refs/heads/topic containing [c1, c2], live is c1.
    repo.refs_mut()
        .update("refs/heads/topic", &c1, None)
        .unwrap();
    let (heads, mut conf_view) = kstore.journal().current_view().unwrap();
    conf_view.refs.insert(
        "refs/heads/topic".into(),
        RefState::Conflicted(vec![c1.to_hex(), c2.to_hex()]),
    );
    kstore
        .journal()
        .commit_op(
            heads,
            &conf_view,
            "tester",
            "default",
            vec![],
            "inject conflict",
        )
        .unwrap();

    // Advance main from c1 -> c2 (HEAD follows main), while topic stays conflicted.
    repo.refs_mut()
        .update("refs/heads/main", &c2, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();
    let (_, view2) = kstore.journal().current_view().unwrap();
    assert!(
        matches!(
            view2.refs.get("refs/heads/topic"),
            Some(RefState::Conflicted(_))
        ),
        "reconcile must preserve RefState::Conflicted when live OID is in targets"
    );
    assert_eq!(
        view2
            .workspaces
            .get("default")
            .map(|w| w.commit_oid.as_str()),
        Some(c2.to_hex().as_str())
    );

    // Detach HEAD directly to c3 (no branch ref points to c3) and delete refs/heads/main?
    // Update HEAD directly to c3 and delete refs/heads/topic & refs/tags/v1.0.
    repo.refs_mut().update("HEAD", &c3, None).unwrap();
    repo.refs_mut().delete("refs/heads/topic", None).unwrap();
    repo.refs_mut().delete("refs/tags/v1.0", None).unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();
    let (_, view3) = kstore.journal().current_view().unwrap();
    assert_eq!(
        view3
            .workspaces
            .get("default")
            .map(|w| w.commit_oid.as_str()),
        Some(c3.to_hex().as_str())
    );
    assert!(view3.visible_heads.contains(&c3.to_hex()));
    // c1 is no longer referenced by any ref or workspace -> pruned from visible_heads.
    assert!(!view3.visible_heads.contains(&c1.to_hex()));
    // c2 is still referenced by refs/heads/main -> retained in visible_heads.
    assert!(view3.visible_heads.contains(&c2.to_hex()));
}

#[test]
fn rebase_commit_algebraic_preserves_merge_secondary_parents_and_pins_refs() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let t0 = put_single_file_tree(&mut repo, "a.txt", b"base\n");
    let c0 = put_raw_commit(&mut repo, t0, vec![], "base\n", 10);
    let t_new = put_single_file_tree(&mut repo, "a.txt", b"base\nnew\n");
    let c_new = put_raw_commit(&mut repo, t_new, vec![c0], "new base\n", 11);
    let t_side = put_single_file_tree(&mut repo, "b.txt", b"side\n");
    let c_side = put_raw_commit(&mut repo, t_side, vec![c0], "side\n", 12);

    let c_merge = put_raw_commit(&mut repo, t_side, vec![c0, c_side], "merge\n", 13);
    let (rebased, _, _) = kstore
        .rebase_commit_algebraic(
            &mut repo,
            &c_merge,
            &c0,
            &c_new,
            "tester",
            MutationCause::Rebase,
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
            true,
        )
        .unwrap();

    let decoded = Commit::decode(&repo.get_object(&rebased).unwrap().payload).unwrap();
    assert_eq!(decoded.parents, vec![c_new, c_side]);

    let keep_oids: BTreeSet<String> = repo
        .refs()
        .list_refs(KEEP_REF_PREFIX)
        .unwrap()
        .into_iter()
        .map(|(_, o)| o.to_hex())
        .collect();
    assert!(keep_oids.contains(&c_merge.to_hex()));
    assert!(keep_oids.contains(&rebased.to_hex()));
}

#[test]
fn a_commit_without_parent_keeps_the_files_of_its_new_base() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let commit = |repo: &mut Repository, name: &str, text: &[u8], ts| {
        let tree = put_single_file_tree(repo, name, text);
        put_raw_commit(repo, tree, vec![], name, ts)
    };
    let base = commit(&mut repo, "a.txt", b"a\n", 10);
    for (name, text, names, conflict) in [
        ("b.txt", b"b\n", vec!["a.txt", "b.txt"], false),
        ("a.txt", b"a\n", vec!["a.txt"], false),
        ("a.txt", b"b\n", vec!["a.txt"], true),
    ] {
        let other = commit(&mut repo, name, text, 11);
        for old_base in [base, other] {
            let (new, _, outcome) = kstore
                .rebase_commit_algebraic(
                    &mut repo,
                    &other,
                    &old_base,
                    &base,
                    "tester",
                    MutationCause::Rebase,
                    SameChangePolicy::Accept,
                    &ResolverRegistry::default(),
                    true,
                )
                .unwrap();
            let new = Commit::decode(&repo.get_object(&new).unwrap().payload).unwrap();
            assert_eq!(new.parents, vec![base], "{name}");
            let tree = repo.get_object(&new.tree).unwrap();
            let tree = Tree::decode(&tree.payload, repo.oid_kind()).unwrap();
            let found: Vec<_> = tree.entries.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(found, names, "{name}");
            let stop = outcome.conflict_manifest.is_some_and(|m| !m.is_empty());
            assert_eq!(stop, conflict, "{name}");
        }
    }
}

#[test]
fn gc_and_prune_all_cleans_obsolete_kmeta_conflicts_and_keep_refs() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let t_base = put_single_file_tree(&mut repo, "f.txt", b"a\n");
    let t_ours = put_single_file_tree(&mut repo, "f.txt", b"b\n");
    let t_theirs = put_single_file_tree(&mut repo, "f.txt", b"c\n");
    let outcome = merge_trees_algebraic(
        repo.store_mut(),
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )
    .unwrap();

    // Create an obsolete conflicted commit that is NOT pointed to by any ref.
    let (c_dead, env_dead) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: vec![],
                author: sig(100),
                committer: sig(100),
                message: "dead conflict\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: outcome.conflict_manifest.clone(),
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    let dead_cid = env_dead.conflict_ref.clone().unwrap();

    // Create a live commit on refs/heads/main and push 4 journal ops so journal retains 2.
    let (c_live, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t_base,
                parents: vec![],
                author: sig(200),
                committer: sig(200),
                message: "live\n".into(),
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
        .update("refs/heads/main", &c_live, None)
        .unwrap();
    let mut prev = Vec::new();
    for i in 0..4usize {
        let mut v = crate::journal::RepoView::default();
        if i == 0 {
            v.visible_heads.insert(c_dead.to_hex());
        } else {
            v.refs.insert(
                "refs/heads/main".into(),
                RefState::resolved(c_live.to_hex()),
            );
        }
        let op = kstore
            .journal()
            .commit_op(prev, &v, "tester", "default", vec![], format!("op {i}"))
            .unwrap();
        prev = vec![op.op_id];
    }

    let (gc_rep, pruned_kmeta, pruned_conflicts, pruned_keeps) =
        kstore.gc_and_prune_all(&mut repo, 2).unwrap();
    assert_eq!(gc_rep.retained_ops, 2);
    assert_eq!(pruned_kmeta, 1);
    assert_eq!(pruned_conflicts, 1);
    assert!(pruned_keeps >= 4); // c_dead + 3 synthetic tree pin commits
    assert!(kstore.get_envelope(&c_dead).unwrap().is_none());
    assert!(kstore.get_conflict_manifest(&dead_cid).is_err());
    assert!(kstore.get_envelope(&c_live).unwrap().is_some());
}

#[test]
fn reconcile_external_git_skips_arks_notes_refs_without_appending_op() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let t1 = put_single_file_tree(&mut repo, "a.txt", b"hello\n");
    let c1 = put_raw_commit(&mut repo, t1, vec![], "initial\n", 100);
    repo.refs_mut()
        .update("refs/heads/main", &c1, None)
        .unwrap();

    let initial = kstore.reconcile_external_git(&repo, "default").unwrap();
    assert!(initial.imported);
    let (heads_before, view_before) = kstore.journal().current_view().unwrap();
    let ops_before = kstore.journal().op_log(100).unwrap().len();
    assert_eq!(ops_before, 1);

    // Mirror a portable history note to `refs/notes/arks/meta` and also touch a sibling ref
    // under `refs/notes/arks/`. Neither may trigger a spurious ExternalGitImport op.
    let note = crate::notes_history::PortableCommitHistoryNote {
        schema: crate::notes_history::HISTORY_NOTES_SCHEMA,
        change_uid: ChangeUid::generate().to_base32(),
        predecessors: vec![],
        cause: Some("create".into()),
        actor: Some("tester".into()),
        provenance: None,
        attestations: vec![],
    };
    let note_tip =
        crate::notes_history::write_commit_history_note(&mut repo, &c1, &note, sig(101)).unwrap();
    repo.refs_mut()
        .update("refs/notes/arks/incoming", &note_tip, None)
        .unwrap();

    let after_create = kstore.reconcile_external_git(&repo, "default").unwrap();
    assert!(
        !after_create.imported,
        "writing refs/notes/arks/meta must not append a K-Journal operation"
    );
    assert!(after_create.changed_refs.is_empty());
    assert!(after_create.operation.is_none());

    // Mutating `refs/notes/arks/meta` again must also leave K-Journal completely untouched.
    let updated_note = crate::notes_history::PortableCommitHistoryNote {
        cause: Some("amend".into()),
        ..note
    };
    crate::notes_history::write_commit_history_note(&mut repo, &c1, &updated_note, sig(102))
        .unwrap();
    let after_update = kstore.reconcile_external_git(&repo, "default").unwrap();
    assert!(!after_update.imported);
    assert!(after_update.changed_refs.is_empty());
    assert!(after_update.operation.is_none());

    let (heads_after, view_after) = kstore.journal().current_view().unwrap();
    let ops_after = kstore.journal().op_log(100).unwrap().len();
    assert_eq!(heads_after, heads_before);
    assert_eq!(ops_after, ops_before);
    assert_eq!(view_after, view_before);
    assert!(
        !view_after
            .refs
            .contains_key(crate::notes_history::HISTORY_NOTES_REF)
    );
    assert!(!view_after.refs.contains_key("refs/notes/arks/incoming"));
}

#[test]
fn get_envelope_rejects_commit_oid_mismatch() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let t1 = put_single_file_tree(&mut repo, "a.txt", b"v1\n");
    let c1 = put_raw_commit(&mut repo, t1, vec![], "c1\n", 10);
    let t2 = put_single_file_tree(&mut repo, "a.txt", b"v2\n");
    let c2 = put_raw_commit(&mut repo, t2, vec![c1], "c2\n", 20);
    let t3 = put_single_file_tree(&mut repo, "a.txt", b"v3\n");
    let c3 = put_raw_commit(&mut repo, t3, vec![c2], "c3\n", 30);

    // Legacy flat mismatch fails closed.
    let wrong_env = KineticEnvelope::new_draft(&c1, ChangeUid::generate());
    let bad_flat = meta_dir(repo.common_dir()).join(format!("{}.json", c2.to_hex()));
    fs::write(&bad_flat, serde_json::to_vec(&wrong_env).unwrap()).unwrap();
    assert!(matches!(
        kstore.get_envelope(&c2),
        Err(KineticError::InvalidFormat(_))
    ));

    // 2-hex sharded mismatch also fails closed.
    let bad_sharded =
        crate::format::sharded_object_path(&meta_dir(repo.common_dir()), &c3.to_hex(), "json")
            .unwrap();
    fs::create_dir_all(bad_sharded.parent().unwrap()).unwrap();
    fs::write(&bad_sharded, serde_json::to_vec(&wrong_env).unwrap()).unwrap();
    assert!(matches!(
        kstore.get_envelope(&c3),
        Err(KineticError::InvalidFormat(_))
    ));
}

#[test]
fn get_conflict_manifest_rejects_bitflip_corruption() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let t_base = put_single_file_tree(&mut repo, "f.txt", b"base\n");
    let t_ours = put_single_file_tree(&mut repo, "f.txt", b"ours\n");
    let t_theirs = put_single_file_tree(&mut repo, "f.txt", b"theirs\n");
    let outcome = merge_trees_algebraic(
        repo.store_mut(),
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )
    .unwrap();
    let manifest = outcome.conflict_manifest.unwrap();
    let cid = kstore.put_conflict_manifest(&manifest).unwrap();
    assert_eq!(kstore.get_conflict_manifest(&cid).unwrap(), manifest);

    // Append trailing whitespace to the sharded file so JSON stays valid but SHA-256 changes.
    let path = resolve_object_path(&conflicts_dir(repo.common_dir()), &cid, "json").unwrap();
    assert_eq!(
        path,
        crate::format::sharded_object_path(&conflicts_dir(repo.common_dir()), &cid, "json")
            .unwrap()
    );
    let mut bytes = fs::read(&path).unwrap();
    bytes.push(b' ');
    fs::write(&path, &bytes).unwrap();

    assert!(matches!(
        kstore.get_conflict_manifest(&cid),
        Err(KineticError::InvalidFormat(_))
    ));
}

#[test]
fn verify_integrity_detects_sidecar_corruption_and_cleans_orphan_temps() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let t_base = put_single_file_tree(&mut repo, "f.txt", b"base\n");
    let t_ours = put_single_file_tree(&mut repo, "f.txt", b"ours\n");
    let t_theirs = put_single_file_tree(&mut repo, "f.txt", b"theirs\n");
    let outcome = merge_trees_algebraic(
        repo.store_mut(),
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )
    .unwrap();
    let (c1, env1) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: vec![],
                author: sig(100),
                committer: sig(100),
                message: "conflicted\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: outcome.conflict_manifest.clone(),
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    let cid = env1.conflict_ref.clone().unwrap();

    let att = crate::attest::record_attestation(
        repo.common_dir(),
        crate::attest::AttestationSpec {
            change_uid: env1.change_uid.to_base32(),
            commit_oid: c1.to_hex(),
            tree_oid: outcome.git_tree_oid.to_hex(),
            command: vec!["cargo".into(), "test".into()],
            exit_code: 0,
            stdout_digest: sha256_hex(b"ok"),
            policy_id: "default".into(),
            actor: "tester".into(),
            prev_attest_oid: None,
        },
    )
    .unwrap();
    let ws_rec = WorkspaceRecord {
        workspace_id: "ws-alpha".into(),
        tier: crate::cow_ws::WorkspaceTier::Physical,
        base_commit_oid: c1.to_hex(),
        current_commit_oid: c1.to_hex(),
        profile: None,
        root_path: None,
        created_at_ms: 1,
        in_memory: None,
    };
    crate::cow_ws::save_workspace_record(repo.common_dir(), &ws_rec).unwrap();
    DirstateV2::default()
        .save(repo.common_dir(), "ws-alpha")
        .unwrap();
    KineticDag::default().save(repo.common_dir()).unwrap();

    let clean = kstore.verify_integrity().unwrap();
    assert!(clean.ok, "unexpected findings: {:?}", clean.findings);
    assert!(clean.orphan_tmp_files.is_empty());
    assert_eq!(clean.checked_meta, 1);
    assert_eq!(clean.checked_conflicts, 1);
    assert_eq!(clean.checked_attestations, 1);
    assert_eq!(clean.checked_workspaces, 2);

    // Disabled marker is also a valid format state.
    disable_kinetic_marker(repo.common_dir()).unwrap();
    assert!(kstore.verify_integrity().unwrap().ok);
    ensure_kinetic_layout(repo.common_dir()).unwrap();

    // Inject orphan `.tmp` files across root store directories AND inside 2-hex buckets.
    for d in [
        kinetic_root(repo.common_dir()),
        meta_dir(repo.common_dir()),
        conflicts_dir(repo.common_dir()),
        attestations_dir(repo.common_dir()),
        workspaces_dir(repo.common_dir()),
        dag_dir(repo.common_dir()),
    ] {
        fs::write(d.join(".orphan.1.0.tmp"), b"torn").unwrap();
    }
    fs::write(meta_dir(repo.common_dir()).join("regular.tmp"), b"orphan").unwrap();
    let meta_path =
        resolve_object_path(&meta_dir(repo.common_dir()), &c1.to_hex(), "json").unwrap();
    let cpath = resolve_object_path(&conflicts_dir(repo.common_dir()), &cid, "json").unwrap();
    let apath = resolve_object_path(
        &attestations_dir(repo.common_dir()),
        &att.attest_oid,
        "json",
    )
    .unwrap();
    fs::write(meta_path.parent().unwrap().join(".sharded.1.tmp"), b"torn").unwrap();
    fs::write(cpath.parent().unwrap().join(".sharded.2.tmp"), b"torn").unwrap();
    fs::write(apath.parent().unwrap().join(".sharded.3.tmp"), b"torn").unwrap();

    let with_tmps = kstore.verify_integrity().unwrap();
    assert!(with_tmps.ok);
    assert_eq!(with_tmps.orphan_tmp_files.len(), 10);
    assert_eq!(kstore.clean_orphan_temps().unwrap(), 10);
    assert!(
        kstore
            .verify_integrity()
            .unwrap()
            .orphan_tmp_files
            .is_empty()
    );

    // Corrupt each subsystem and confirm all findings are reported fail-closed.
    fs::write(format_path(repo.common_dir()), b"corrupt-format\n").unwrap();
    let mut dangling_env = env1.clone();
    dangling_env.conflict_ref = Some("0".repeat(64));
    fs::write(&meta_path, serde_json::to_vec(&dangling_env).unwrap()).unwrap();

    let mut cbytes = fs::read(&cpath).unwrap();
    cbytes.push(b' ');
    fs::write(&cpath, &cbytes).unwrap();

    let mut tampered_att = att.clone();
    tampered_att.exit_code = 1;
    fs::write(&apath, serde_json::to_vec(&tampered_att).unwrap()).unwrap();

    let ds_bin = workspaces_dir(repo.common_dir()).join("ws-alpha.dirstate.bin");
    let ds_target = if ds_bin.is_file() {
        ds_bin
    } else {
        workspaces_dir(repo.common_dir()).join("ws-alpha.dirstate.json")
    };
    fs::write(&ds_target, b"{truncated").unwrap();

    let mut bad_ws = ws_rec;
    bad_ws.workspace_id = "ws-wrong".into();
    fs::write(
        workspaces_dir(repo.common_dir()).join("ws-alpha.json"),
        serde_json::to_vec(&bad_ws).unwrap(),
    )
    .unwrap();
    fs::write(dag_dir(repo.common_dir()).join("index.bin"), b"ARKSDAG2bad").unwrap();

    let corrupt = kstore.verify_integrity().unwrap();
    assert!(!corrupt.ok);
    let subsystems: BTreeSet<&str> = corrupt
        .findings
        .iter()
        .map(|f| f.subsystem.as_str())
        .collect();
    for expected in [
        "format",
        "meta",
        "conflicts",
        "attestations",
        "dirstate",
        "workspaces",
        "dag",
    ] {
        assert!(
            subsystems.contains(expected),
            "missing expected finding for subsystem `{expected}`; got {subsystems:?}"
        );
    }
}

#[test]
fn verify_integrity_accepts_legacy_flat_and_rejects_non_hex_dirs_in_sidecars() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let t1 = put_single_file_tree(&mut repo, "a.txt", b"v1\n");
    let c1 = put_raw_commit(&mut repo, t1, vec![], "legacy flat\n", 10);
    let legacy_env = KineticEnvelope::new_draft(&c1, ChangeUid::generate());
    fs::write(
        meta_dir(repo.common_dir()).join(format!("{}.json", c1.to_hex())),
        serde_json::to_vec(&legacy_env).unwrap(),
    )
    .unwrap();
    // Legacy `dag/index.json` also validates cleanly.
    let dag = KineticDag::build_from_repo(&repo, &[c1]).unwrap();
    fs::write(
        dag_dir(repo.common_dir()).join("index.json"),
        serde_json::to_vec(&dag).unwrap(),
    )
    .unwrap();

    let clean = kstore.verify_integrity().unwrap();
    assert!(clean.ok, "unexpected findings: {:?}", clean.findings);
    assert_eq!(clean.checked_meta, 1);

    // Non-2-hex directories and nested subdirs inside 2-hex buckets MUST be flagged.
    fs::create_dir_all(meta_dir(repo.common_dir()).join("zz")).unwrap();
    fs::create_dir_all(conflicts_dir(repo.common_dir()).join("nothex")).unwrap();
    fs::create_dir_all(
        attestations_dir(repo.common_dir())
            .join("ab")
            .join("nested"),
    )
    .unwrap();

    let bad = kstore.verify_integrity().unwrap();
    assert!(!bad.ok);
    assert!(
        bad.findings
            .iter()
            .any(|f| f.subsystem == "meta" && f.message.contains("non-2-hex directory `zz`"))
    );
    assert!(bad.findings.iter().any(|f| {
        f.subsystem == "conflicts" && f.message.contains("non-2-hex directory `nothex`")
    }));
    assert!(bad.findings.iter().any(|f| {
        f.subsystem == "attestations" && f.message.contains("unexpected non-file entry `nested`")
    }));
}

#[test]
fn conflict_manifest_and_verify_integrity_reject_path_traversal_ids() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let t_base = put_single_file_tree(&mut repo, "f.txt", b"base\n");
    let t_ours = put_single_file_tree(&mut repo, "f.txt", b"ours\n");
    let t_theirs = put_single_file_tree(&mut repo, "f.txt", b"theirs\n");
    let outcome = merge_trees_algebraic(
        repo.store_mut(),
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )
    .unwrap();
    let (c1, env1) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: vec![],
                author: sig(100),
                committer: sig(100),
                message: "conflicted\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: outcome.conflict_manifest.clone(),
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    let cid = env1.conflict_ref.clone().unwrap();

    // Trimmed and uppercase hex IDs normalize safely.
    assert!(
        kstore
            .get_conflict_manifest(&format!("  {}  ", cid.to_ascii_uppercase()))
            .is_ok()
    );

    // Missing valid IDs return NotFound / Ok(None) cleanly.
    assert!(matches!(
        kstore.get_conflict_manifest(&"a".repeat(64)),
        Err(KineticError::NotFound(_))
    ));
    let absent_oid = Oid::from_hex(&"b".repeat(40)).unwrap();
    assert_eq!(kstore.get_envelope(&absent_oid).unwrap(), None);

    // Traversal, empty, separator, and NUL IDs fail closed with InvalidFormat.
    let traversal = format!("../meta/{}", c1.to_hex());
    for bad in [
        "",
        "   ",
        ".",
        "..",
        "a/b",
        "a\\b",
        "abc\0def",
        "c:drive",
        traversal.as_str(),
    ] {
        assert!(
            matches!(
                kstore.get_conflict_manifest(bad),
                Err(KineticError::InvalidFormat(_))
            ),
            "expected InvalidFormat for bad conflict manifest id `{bad:?}`"
        );
    }

    // Poison sharded envelope conflict_ref with a traversal pointing at an existing file in meta/.
    let mut poisoned_env = env1;
    poisoned_env.conflict_ref = Some(traversal);
    let env_path = resolve_object_path(&meta_dir(repo.common_dir()), &c1.to_hex(), "json").unwrap();
    fs::write(&env_path, serde_json::to_vec(&poisoned_env).unwrap()).unwrap();

    let report = kstore.verify_integrity().unwrap();
    assert!(!report.ok);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.subsystem == "meta" && f.message.contains("invalid conflict_ref")),
        "expected invalid conflict_ref finding, got: {:?}",
        report.findings
    );
}
