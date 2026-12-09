use super::binary::{BINARY_HEADER_LEN, CHECKSUM_LEN, NODE_RECORD_LEN};
use super::*;
use arks_hash::ObjectFormat;
use arks_object::{RawObject, Signature, TreeEntry, TreeMode};
use arks_store::ObjectStore;
use sha2::{Digest, Sha256};
use std::sync::Arc;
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

fn test_sig(ts: i64) -> Signature {
    Signature {
        name: "Dag Tester".into(),
        email: "test@example.invalid".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn put_blob(repo: &mut Repository, content: &[u8]) -> Oid {
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, content),
        )
        .unwrap()
}

fn put_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
    let payload = Tree::new(entries).unwrap().encode().unwrap();
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, payload),
        )
        .unwrap()
}

fn put_commit(repo: &mut Repository, tree: Oid, parents: Vec<Oid>, msg: &str, ts: i64) -> Oid {
    let payload = Commit {
        tree,
        parents,
        author: test_sig(ts),
        committer: test_sig(ts),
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
fn bloom_zero_false_negatives_across_file_dir_transitions_and_merges() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());

    let keep_blob = put_blob(&mut repo, b"unchanged\n");
    let file_blob = put_blob(&mut repo, b"entry as regular file\n");
    let t_file = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "entry".into(),
                oid: file_blob,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "keep.txt".into(),
                oid: keep_blob,
            },
        ],
    );
    let c_file = put_commit(&mut repo, t_file, vec![], "entry as file\n", 10);

    // Transition file -> directory with nested descendants.
    let alpha_blob = put_blob(&mut repo, b"alpha\n");
    let beta_blob = put_blob(&mut repo, b"fn beta() {}\n");
    let sub_tree = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "beta.rs".into(),
            oid: beta_blob,
        }],
    );
    let entry_dir_tree = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "alpha.txt".into(),
                oid: alpha_blob,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "sub".into(),
                oid: sub_tree,
            },
        ],
    );
    let t_dir = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::Tree,
                name: "entry".into(),
                oid: entry_dir_tree,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "keep.txt".into(),
                oid: keep_blob,
            },
        ],
    );
    let c_dir = put_commit(&mut repo, t_dir, vec![c_file], "entry file->dir\n", 20);

    // Transition directory -> file again (deleting all nested descendants).
    let file2_blob = put_blob(&mut repo, b"entry back to file\n");
    let t_back_file = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "entry".into(),
                oid: file2_blob,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "keep.txt".into(),
                oid: keep_blob,
            },
        ],
    );
    let c_back_file = put_commit(&mut repo, t_back_file, vec![c_dir], "entry dir->file\n", 30);

    // Side branch modifying `side/only.rs`.
    let side_blob = put_blob(&mut repo, b"pub fn side() {}\n");
    let side_tree = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "only.rs".into(),
            oid: side_blob,
        }],
    );
    let t_side = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "entry".into(),
                oid: file_blob,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "keep.txt".into(),
                oid: keep_blob,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "side".into(),
                oid: side_tree,
            },
        ],
    );
    let c_side = put_commit(&mut repo, t_side, vec![c_file], "side branch\n", 40);

    // Ours-style merge keeping first parent's tree identically while differing from parent 2.
    let c_merge_ours = put_commit(
        &mut repo,
        t_back_file,
        vec![c_back_file, c_side],
        "merge ours\n",
        50,
    );

    let dag = KineticDag::build_from_repo(&repo, &[c_merge_ours]).unwrap();
    dag.verify_integrity().unwrap();

    let dir_bloom = dag.node(&c_dir.to_hex()).unwrap().changed_paths;
    for expected in ["entry", "entry/alpha.txt", "entry/sub", "entry/sub/beta.rs"] {
        assert!(
            dir_bloom.may_contain(expected),
            "file->dir bloom false negative for `{expected}`"
        );
    }

    let back_bloom = dag.node(&c_back_file.to_hex()).unwrap().changed_paths;
    for expected in ["entry", "entry/alpha.txt", "entry/sub", "entry/sub/beta.rs"] {
        assert!(
            back_bloom.may_contain(expected),
            "dir->file bloom false negative for `{expected}`"
        );
    }

    let merge_bloom = dag.node(&c_merge_ours.to_hex()).unwrap().changed_paths;
    for expected in ["entry", "side", "side/only.rs"] {
        assert!(
            merge_bloom.may_contain(expected),
            "merge bloom false negative vs secondary parent for `{expected}`"
        );
    }
}

#[test]
fn update_incremental_matches_full_rebuild_across_complex_dag() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());

    let mk_tree = |repo: &mut Repository, path: &str, data: &[u8]| {
        let b = put_blob(repo, data);
        put_tree(
            repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: path.into(),
                oid: b,
            }],
        )
    };

    let t1 = mk_tree(&mut repo, "r1.txt", b"r1\n");
    let r1 = put_commit(&mut repo, t1, vec![], "r1\n", 10);
    let t2 = mk_tree(&mut repo, "a1.txt", b"a1\n");
    let a1 = put_commit(&mut repo, t2, vec![r1], "a1\n", 20);
    let t3 = mk_tree(&mut repo, "r2.txt", b"r2\n");
    let r2 = put_commit(&mut repo, t3, vec![], "r2\n", 30);

    // Wave 1: initial build + idempotent no-op incremental update.
    let mut inc = KineticDag::build_from_repo(&repo, &[a1, r2]).unwrap();
    assert_eq!(inc.len(), 3);
    assert_eq!(inc.update_incremental(&repo, &[a1, r2], true).unwrap(), 0);

    // Wave 2: diverging branches + first merge.
    let t4 = mk_tree(&mut repo, "a2.txt", b"a2\n");
    let a2 = put_commit(&mut repo, t4, vec![a1], "a2\n", 40);
    let t5 = mk_tree(&mut repo, "b1.txt", b"b1\n");
    let b1 = put_commit(&mut repo, t5, vec![r1], "b1\n", 50);
    let t6 = mk_tree(&mut repo, "m1.txt", b"m1\n");
    let m1 = put_commit(&mut repo, t6, vec![a2, b1], "m1\n", 60);

    assert_eq!(inc.update_incremental(&repo, &[m1], true).unwrap(), 3);
    assert_eq!(inc.len(), 6);
    inc.verify_integrity().unwrap();

    // Wave 3: criss-cross merge + second-root child + 3-parent octopus merge.
    let t7 = mk_tree(&mut repo, "m2.txt", b"m2\n");
    let m2 = put_commit(&mut repo, t7, vec![b1, a2], "m2\n", 70);
    let t8 = mk_tree(&mut repo, "c1.txt", b"c1\n");
    let c1 = put_commit(&mut repo, t8, vec![r2], "c1\n", 80);
    let t9 = mk_tree(&mut repo, "octo.txt", b"octo\n");
    let octo = put_commit(&mut repo, t9, vec![m1, m2, c1], "octo\n", 90);

    assert_eq!(inc.update_incremental(&repo, &[octo], true).unwrap(), 3);
    assert_eq!(inc.len(), 9);
    inc.verify_integrity().unwrap();

    let full = KineticDag::build_from_repo(&repo, &[octo]).unwrap();
    full.verify_integrity().unwrap();

    let inc_oids: BTreeSet<String> = inc.all_oids().into_iter().collect();
    let full_oids: BTreeSet<String> = full.all_oids().into_iter().collect();
    assert_eq!(inc_oids, full_oids);

    for x in &full_oids {
        assert_eq!(inc.parents_of(x), full.parents_of(x));
        let inc_kids: BTreeSet<String> = inc.children_of(x).into_iter().collect();
        let full_kids: BTreeSet<String> = full.children_of(x).into_iter().collect();
        assert_eq!(inc_kids, full_kids);
        assert_eq!(
            inc.ancestors_of(std::slice::from_ref(x)),
            full.ancestors_of(std::slice::from_ref(x))
        );
        assert_eq!(
            inc.descendants_of(std::slice::from_ref(x)),
            full.descendants_of(std::slice::from_ref(x))
        );
        let n_inc = inc.node(x).unwrap();
        let n_full = full.node(x).unwrap();
        assert_eq!(n_inc.tree_oid, n_full.tree_oid);
        assert_eq!(n_inc.generation, n_full.generation);
        assert_eq!(n_inc.has_merge_ancestor, n_full.has_merge_ancestor);
        assert_eq!(n_inc.changed_paths, n_full.changed_paths);

        for y in &full_oids {
            assert_eq!(
                inc.is_ancestor(x, y),
                full.is_ancestor(x, y),
                "ancestry mismatch for ({x}, {y})"
            );
        }
    }
    assert_eq!(inc.heads_of(&full_oids), full.heads_of(&full_oids));
    assert_eq!(inc.roots_of(&full_oids), full.roots_of(&full_oids));

    // Incremental update starting from `KineticDag::default()` also succeeds cleanly.
    let mut from_default = KineticDag::default();
    assert_eq!(
        from_default
            .update_incremental(&repo, &[octo], true)
            .unwrap(),
        9
    );
    from_default.verify_integrity().unwrap();
}

#[test]
fn verify_integrity_rejects_corrupted_invariants() {
    let base = KineticDag::from_edges(&[
        ("r0".into(), vec![]),
        ("a1".into(), vec!["r0".into()]),
        ("b1".into(), vec!["r0".into()]),
        ("m2".into(), vec!["a1".into(), "b1".into()]),
    ]);
    base.verify_integrity().unwrap();
    KineticDag::default().verify_integrity().unwrap();

    // Unsupported version.
    let mut bad_ver = base.clone();
    bad_ver.version = 99;
    assert!(matches!(
        bad_ver.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    let mut zero_ver_nonempty = base.clone();
    zero_ver_nonempty.version = 0;
    assert!(matches!(
        zero_ver_nonempty.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Duplicate OID.
    let mut dup_oid = base.clone();
    dup_oid.nodes.push(dup_oid.nodes[0].clone());
    dup_oid.rebuild_lookup_tables();
    assert!(matches!(
        dup_oid.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Stale lookup table.
    let mut stale_idx = base.clone();
    stale_idx.oid_to_idx.clear();
    assert!(matches!(
        stale_idx.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Self-cycle.
    let mut self_cycle = base.clone();
    self_cycle.nodes[0].parents = vec![0];
    assert!(matches!(
        self_cycle.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Two-node cycle.
    let mut two_cycle = base.clone();
    two_cycle.nodes[0].parents = vec![1];
    two_cycle.nodes[1].parents = vec![0];
    assert!(matches!(
        two_cycle.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Bad generation (equal to parent / zero on root).
    let mut bad_gen = base.clone();
    bad_gen.nodes[1].generation = bad_gen.nodes[0].generation;
    assert!(matches!(
        bad_gen.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    let mut zero_gen = base.clone();
    zero_gen.nodes[0].generation = 0;
    assert!(matches!(
        zero_gen.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Out-of-bounds parent index.
    let mut oob_parent = base.clone();
    oob_parent.nodes[1].parents = vec![999];
    assert!(matches!(
        oob_parent.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Violated `has_merge_ancestor`.
    let mut bad_merge_flag = base.clone();
    bad_merge_flag.nodes[3].has_merge_ancestor = false;
    assert!(matches!(
        bad_merge_flag.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Inverted Euler interval (`entry > exit`).
    let mut inv_interval = base.clone();
    inv_interval.nodes[0].entry = 10;
    inv_interval.nodes[0].exit = 2;
    assert!(matches!(
        inv_interval.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Child Euler interval escaping first parent.
    let mut escaped_interval = base.clone();
    escaped_interval.nodes[1].exit = escaped_interval.nodes[0].exit + 5;
    assert!(matches!(
        escaped_interval.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    // Overlapping sibling intervals inside parent `[1, 10]`.
    let mut overlap_siblings = KineticDag::from_edges(&[
        ("r0".into(), vec![]),
        ("s1".into(), vec!["r0".into()]),
        ("s2".into(), vec!["r0".into()]),
    ]);
    overlap_siblings.nodes[0].entry = 1;
    overlap_siblings.nodes[0].exit = 10;
    overlap_siblings.nodes[1].entry = 2;
    overlap_siblings.nodes[1].exit = 6;
    overlap_siblings.nodes[2].entry = 4;
    overlap_siblings.nodes[2].exit = 8;
    assert!(matches!(
        overlap_siblings.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));
}

#[test]
fn load_or_rebuild_auto_heals_missing_corrupt_and_tampered_index() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let common = repo.common_dir().to_path_buf();

    let b1 = put_blob(&mut repo, b"v1\n");
    let t1 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "f.txt".into(),
            oid: b1,
        }],
    );
    let c1 = put_commit(&mut repo, t1, vec![], "c1\n", 10);

    let b2 = put_blob(&mut repo, b"v2\n");
    let t2 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "f.txt".into(),
            oid: b2,
        }],
    );
    let c2 = put_commit(&mut repo, t2, vec![c1], "c2\n", 20);

    let b3 = put_blob(&mut repo, b"v3\n");
    let t3 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "f.txt".into(),
            oid: b3,
        }],
    );
    let c3 = put_commit(&mut repo, t3, vec![c2], "c3\n", 30);

    // 1. Missing index -> builds from scratch.
    let initial = KineticDag::load_or_rebuild(&common, &repo, &[c2]).unwrap();
    assert_eq!(initial.len(), 2);
    initial.verify_integrity().unwrap();
    initial.save(&common).unwrap();

    // 2. Healthy persisted index + new commit -> loads and updates incrementally.
    let updated = KineticDag::load_or_rebuild(&common, &repo, &[c3]).unwrap();
    assert_eq!(updated.len(), 3);
    assert!(updated.is_ancestor(&c1.to_hex(), &c3.to_hex()));
    updated.verify_integrity().unwrap();

    // 3. Corrupt truncated binary index -> `load` fails closed, `load_or_rebuild` rebuilds cleanly.
    let bin_path = dag_dir(&common).join("index.bin");
    assert!(bin_path.is_file());
    fs::write(&bin_path, b"ARKSDAG2truncated").unwrap();
    assert!(KineticDag::load(&common).is_err());
    let healed_bin = KineticDag::load_or_rebuild(&common, &repo, &[c3]).unwrap();
    assert_eq!(healed_bin.len(), 3);
    assert!(healed_bin.is_ancestor(&c1.to_hex(), &c3.to_hex()));
    healed_bin.verify_integrity().unwrap();

    // 4. Valid binary framing with tampered Euler interval -> fails `verify_integrity`, auto-heals.
    let mut tampered = healed_bin.clone();
    tampered.nodes[0].entry = 500;
    tampered.nodes[0].exit = 1;
    tampered.save(&common).unwrap();

    let loaded_bad = KineticDag::load(&common).unwrap().unwrap();
    assert!(matches!(
        loaded_bad.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    let healed_integrity = KineticDag::load_or_rebuild(&common, &repo, &[c3]).unwrap();
    assert_eq!(healed_integrity.len(), 3);
    assert!(healed_integrity.is_ancestor(&c1.to_hex(), &c3.to_hex()));
    healed_integrity.verify_integrity().unwrap();
}

#[test]
fn corrupted_cyclic_in_memory_dag_never_panics_or_loops() {
    let mut dag = KineticDag {
        version: KineticDag::FORMAT_VERSION,
        nodes: vec![
            DagNode {
                oid: "cyc_a".into(),
                tree_oid: String::new(),
                parents: vec![1],
                generation: 2,
                entry: 0,
                exit: 0,
                has_merge_ancestor: true,
                changed_paths: PathBloom::default(),
            },
            DagNode {
                oid: "cyc_b".into(),
                tree_oid: String::new(),
                parents: vec![0, 777],
                generation: 3,
                entry: 0,
                exit: 0,
                has_merge_ancestor: true,
                changed_paths: PathBloom::default(),
            },
            DagNode {
                oid: "self_c".into(),
                tree_oid: String::new(),
                parents: vec![2, 999],
                generation: 1,
                entry: 0,
                exit: 0,
                has_merge_ancestor: true,
                changed_paths: PathBloom::default(),
            },
        ],
        oid_to_idx: HashMap::from([
            ("cyc_a".into(), 0),
            ("cyc_b".into(), 1),
            ("self_c".into(), 2),
            ("ghost".into(), 555),
        ]),
        children_map: vec![vec![1, 888], vec![0], vec![2, 999]],
        fp_prev_merge: Vec::new(),
    };

    assert!(matches!(
        dag.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));

    assert!(dag.node("ghost").is_none());
    assert_eq!(dag.parents_of("cyc_a"), vec!["cyc_b".to_string()]);
    assert_eq!(dag.parents_of("cyc_b"), vec!["cyc_a".to_string()]);
    assert_eq!(dag.parents_of("self_c"), vec!["self_c".to_string()]);
    assert!(dag.parents_of("ghost").is_empty());

    assert_eq!(dag.children_of("cyc_a"), vec!["cyc_b".to_string()]);
    assert_eq!(dag.children_of("self_c"), vec!["self_c".to_string()]);
    assert!(dag.children_of("ghost").is_empty());

    let _ = dag.is_ancestor("cyc_a", "cyc_b");
    let _ = dag.is_ancestor("cyc_b", "cyc_a");
    assert!(dag.is_ancestor("self_c", "self_c"));
    assert!(!dag.is_ancestor("ghost", "ghost"));
    assert!(!dag.is_ancestor_idx(999, 0));
    assert!(!dag.is_ancestor_idx(999, 999));

    let ancs = dag.ancestors_of(&["cyc_a".into(), "self_c".into(), "ghost".into()]);
    assert!(ancs.contains("cyc_a"));
    assert!(ancs.contains("cyc_b"));
    assert!(ancs.contains("self_c"));
    assert!(!ancs.contains("ghost"));

    let descs = dag.descendants_of(&["cyc_a".into(), "self_c".into(), "ghost".into()]);
    assert!(descs.contains("cyc_a"));
    assert!(descs.contains("cyc_b"));
    assert!(descs.contains("self_c"));

    let _ = dag.heads_of(&ancs);
    let _ = dag.roots_of(&ancs);
    let segs = dag.linear_segments();
    assert!(!segs.is_empty());

    // Even rebuilding derived indexes on cyclic corrupt state terminates safely.
    dag.rebuild_derived_indexes();
    assert!(matches!(
        dag.verify_integrity(),
        Err(KineticError::InvalidFormat(_))
    ));
}

#[test]
fn binary_roundtrip_sha1_sha256_and_empty_dag() {
    // 1. Empty DAG round-trip.
    let empty = KineticDag::default();
    let empty_bin = empty.to_binary().unwrap();
    let empty_dec = KineticDag::from_binary(&empty_bin).unwrap();
    assert!(empty_dec.is_empty());
    empty_dec.verify_integrity().unwrap();
    let empty_view = KineticDagView::from_bytes(Arc::from(empty_bin)).unwrap();
    assert_eq!(empty_view.node_count(), 0);
    assert_eq!(empty_view.generation(0), None);

    // 2. SHA-1 DAG round-trip with merges, trees, and PathBlooms.
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let mk_tree = |repo: &mut Repository, path: &str, data: &[u8]| {
        let b = put_blob(repo, data);
        put_tree(
            repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: path.into(),
                oid: b,
            }],
        )
    };
    let t0 = mk_tree(&mut repo, "root.rs", b"root\n");
    let c0 = put_commit(&mut repo, t0, vec![], "c0\n", 10);
    let t1 = mk_tree(&mut repo, "left.rs", b"left\n");
    let c1 = put_commit(&mut repo, t1, vec![c0], "c1\n", 20);
    let t2 = mk_tree(&mut repo, "right.rs", b"right\n");
    let c2 = put_commit(&mut repo, t2, vec![c0], "c2\n", 30);
    let t3 = mk_tree(&mut repo, "merged.rs", b"merged\n");
    let c3 = put_commit(&mut repo, t3, vec![c1, c2], "c3\n", 40);

    let sha1_dag = KineticDag::build_from_repo(&repo, &[c3]).unwrap();
    sha1_dag.verify_integrity().unwrap();
    let sha1_bin = sha1_dag.to_binary().unwrap();
    let sha1_dec = KineticDag::from_binary(&sha1_bin).unwrap();
    sha1_dec.verify_integrity().unwrap();
    assert_eq!(sha1_dec.nodes, sha1_dag.nodes);

    // 3. SHA-256 DAG round-trip (64-char hex OIDs, mixed tree_oid present & empty).
    let s0 = format!("{:064x}", 0x101u64);
    let s1 = format!("{:064x}", 0x202u64);
    let s2 = format!("{:064x}", 0x303u64);
    let s3 = format!("{:064x}", 0x404u64);
    let mut sha256_dag = KineticDag::from_edges(&[
        (s0.clone(), vec![]),
        (s1.clone(), vec![s0.clone()]),
        (s2.clone(), vec![s0.clone()]),
        (s3.clone(), vec![s1.clone(), s2.clone()]),
    ]);
    sha256_dag.nodes[0].tree_oid = format!("{:064x}", 0xaaaau64);
    sha256_dag.nodes[1]
        .changed_paths
        .insert_path("src/alpha/a.rs");
    sha256_dag.nodes[3]
        .changed_paths
        .insert_path("docs/readme.md");
    sha256_dag.verify_integrity().unwrap();

    let sha256_bin = sha256_dag.to_binary().unwrap();
    let sha256_dec = KineticDag::from_binary(&sha256_bin).unwrap();
    sha256_dec.verify_integrity().unwrap();
    assert_eq!(sha256_dec.nodes, sha256_dag.nodes);

    let sha256_view = KineticDagView::from_bytes(Arc::from(sha256_bin)).unwrap();
    assert_eq!(sha256_view.node_count(), 4);
    assert_eq!(sha256_view.oid_kind(), OidKind::Sha256);
    let o0 = Oid::from_hex(&s0).unwrap();
    let o1 = Oid::from_hex(&s1).unwrap();
    let o2 = Oid::from_hex(&s2).unwrap();
    let o3 = Oid::from_hex(&s3).unwrap();
    assert!(sha256_view.is_ancestor(&o0, &o3));
    assert!(sha256_view.is_ancestor(&o2, &o3));
    assert!(!sha256_view.is_ancestor(&o1, &o2));
    assert!(sha256_view.may_touch_path(&o1, "src/alpha/a.rs"));
    assert!(sha256_view.may_touch_path(&o1, "src/alpha"));
    assert!(!sha256_view.may_touch_path(&o2, "src/alpha/a.rs"));
    // SHA-1 query against SHA-256 view must return None / false cleanly.
    assert_eq!(sha256_view.lookup_idx(&c0), None);
    assert!(!sha256_view.may_touch_path(&c0, "root.rs"));
}

#[test]
fn kinetic_dag_view_zero_copy_parity_against_kinetic_dag() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let common = repo.common_dir().to_path_buf();

    let mk_nested_tree = |repo: &mut Repository, dir_name: &str, file_name: &str, data: &[u8]| {
        let b = put_blob(repo, data);
        let sub = put_tree(
            repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: file_name.into(),
                oid: b,
            }],
        );
        put_tree(
            repo,
            vec![TreeEntry {
                mode: TreeMode::Tree,
                name: dir_name.into(),
                oid: sub,
            }],
        )
    };

    let t0 = mk_nested_tree(&mut repo, "core", "init.rs", b"v0\n");
    let r0 = put_commit(&mut repo, t0, vec![], "r0\n", 10);
    let t1 = mk_nested_tree(&mut repo, "core", "a1.rs", b"a1\n");
    let a1 = put_commit(&mut repo, t1, vec![r0], "a1\n", 20);
    let t2 = mk_nested_tree(&mut repo, "core", "a2.rs", b"a2\n");
    let a2 = put_commit(&mut repo, t2, vec![a1], "a2\n", 30);
    let t3 = mk_nested_tree(&mut repo, "net", "b1.rs", b"b1\n");
    let b1 = put_commit(&mut repo, t3, vec![r0], "b1\n", 40);
    let t4 = mk_nested_tree(&mut repo, "net", "m1.rs", b"m1\n");
    let m1 = put_commit(&mut repo, t4, vec![a2, b1], "m1\n", 50);
    let t5 = mk_nested_tree(&mut repo, "cli", "m2.rs", b"m2\n");
    let m2 = put_commit(&mut repo, t5, vec![b1, a2], "m2\n", 60);
    let t6 = mk_nested_tree(&mut repo, "root2", "r2.rs", b"r2\n");
    let r2 = put_commit(&mut repo, t6, vec![], "r2\n", 70);
    let t7 = mk_nested_tree(&mut repo, "final", "octo.rs", b"octo\n");
    let octo = put_commit(&mut repo, t7, vec![m1, m2, r2], "octo\n", 80);

    let dag = KineticDag::build_from_repo(&repo, &[octo]).unwrap();
    dag.verify_integrity().unwrap();
    dag.save(&common).unwrap();

    let view = KineticDagView::open(&common).unwrap().unwrap();
    assert_eq!(view.node_count(), dag.len());

    let oids = [r0, a1, a2, b1, m1, m2, r2, octo];
    let probe_paths = [
        "core",
        "core/init.rs",
        "core/a1.rs",
        "core/a2.rs",
        "net/b1.rs",
        "net/m1.rs",
        "cli/m2.rs",
        "root2/r2.rs",
        "final/octo.rs",
        "nonexistent/path.rs",
    ];

    for &x in &oids {
        let x_hex = x.to_hex();
        let idx = view.lookup_idx(&x).unwrap();
        assert_eq!(Some(idx), dag.index_of(&x_hex));
        assert_eq!(
            view.generation(idx),
            Some(dag.node(&x_hex).unwrap().generation)
        );

        for &y in &oids {
            assert_eq!(
                view.is_ancestor(&x, &y),
                dag.is_ancestor(&x_hex, &y.to_hex()),
                "KineticDagView ancestry mismatch for ({x_hex}, {})",
                y.to_hex()
            );
        }
        let node_bloom = dag.node(&x_hex).unwrap().changed_paths;
        for path in probe_paths {
            assert_eq!(
                view.may_touch_path(&x, path),
                node_bloom.may_contain(path),
                "KineticDagView bloom mismatch for ({x_hex}, {path})"
            );
        }
    }

    // Absent commit OID returns None / false cleanly.
    let absent = Oid::from_hex(&"f".repeat(40)).unwrap();
    assert_eq!(view.lookup_idx(&absent), None);
    assert!(!view.is_ancestor(&absent, &octo));
    assert!(!view.is_ancestor(&r0, &absent));
    assert!(!view.is_ancestor(&absent, &absent));
    assert!(!view.may_touch_path(&absent, "core/init.rs"));
}

#[test]
fn binary_rejects_one_bit_tamper_truncation_bad_magic_and_corrupt_tables() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let b1 = put_blob(&mut repo, b"hello\n");
    let t1 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "hello.txt".into(),
            oid: b1,
        }],
    );
    let c1 = put_commit(&mut repo, t1, vec![], "c1\n", 10);
    let b2 = put_blob(&mut repo, b"world\n");
    let t2 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "world.txt".into(),
            oid: b2,
        }],
    );
    let c2 = put_commit(&mut repo, t2, vec![c1], "c2\n", 20);

    let dag = KineticDag::build_from_repo(&repo, &[c2]).unwrap();
    let valid = dag.to_binary().unwrap();

    // 1. Every single 1-bit flip across header, tables, bloom pool, and checksum MUST fail closed.
    for byte_pos in [
        0usize,
        8,
        12,
        16,
        28,
        valid.len() / 2,
        valid.len() - 33,
        valid.len() - 1,
    ] {
        let mut tampered = valid.clone();
        tampered[byte_pos] ^= 0x01;
        assert!(
            matches!(
                KineticDag::from_binary(&tampered),
                Err(KineticError::InvalidFormat(_))
            ),
            "1-bit tamper at byte {byte_pos} must fail KineticDag::from_binary"
        );
        assert!(
            matches!(
                KineticDagView::from_bytes(Arc::from(tampered)),
                Err(KineticError::InvalidFormat(_))
            ),
            "1-bit tamper at byte {byte_pos} must fail KineticDagView::from_bytes"
        );
    }

    // 2. Truncation at multiple offsets + trailing garbage MUST fail closed.
    for cut in [
        0usize,
        7,
        27,
        BINARY_HEADER_LEN + CHECKSUM_LEN - 1,
        valid.len() - 1,
    ] {
        let truncated = valid[..cut].to_vec();
        assert!(
            matches!(
                KineticDag::from_binary(&truncated),
                Err(KineticError::InvalidFormat(_))
            ),
            "truncation to {cut} bytes must fail"
        );
        assert!(
            matches!(
                KineticDagView::from_bytes(Arc::from(truncated)),
                Err(KineticError::InvalidFormat(_))
            ),
            "truncation to {cut} bytes must fail view"
        );
    }
    let mut with_trailing = valid.clone();
    with_trailing.push(0x00);
    assert!(matches!(
        KineticDag::from_binary(&with_trailing),
        Err(KineticError::InvalidFormat(_))
    ));

    // 3. Even with a recomputed valid SHA-256 checksum, bad version or corrupt table bounds fail closed.
    let mut bad_ver = valid.clone();
    bad_ver[8..12].copy_from_slice(&99u32.to_le_bytes());
    let payload_len = bad_ver.len() - CHECKSUM_LEN;
    let digest = Sha256::digest(&bad_ver[..payload_len]);
    bad_ver[payload_len..].copy_from_slice(&digest);
    assert!(matches!(
        KineticDag::from_binary(&bad_ver),
        Err(KineticError::InvalidFormat(_))
    ));

    // Corrupt parent index (out of bounds) with valid checksum -> must fail closed.
    let mut bad_parent = valid;
    let parents_off = BINARY_HEADER_LEN + 2 * 20 + 2 * 24 + 2 * 20 + 2 * NODE_RECORD_LEN;
    bad_parent[parents_off..parents_off + 4].copy_from_slice(&999u32.to_le_bytes());
    let p_len = bad_parent.len() - CHECKSUM_LEN;
    let p_digest = Sha256::digest(&bad_parent[..p_len]);
    bad_parent[p_len..].copy_from_slice(&p_digest);
    assert!(matches!(
        KineticDag::from_binary(&bad_parent),
        Err(KineticError::InvalidFormat(_))
    ));
}

#[test]
fn legacy_index_json_fallback_and_upgrade_on_save() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_temp_repo(dir.path());
    let common = repo.common_dir().to_path_buf();

    let b1 = put_blob(&mut repo, b"legacy\n");
    let t1 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "legacy.txt".into(),
            oid: b1,
        }],
    );
    let c1 = put_commit(&mut repo, t1, vec![], "legacy\n", 10);
    let dag = KineticDag::build_from_repo(&repo, &[c1]).unwrap();

    ensure_kinetic_layout(&common).unwrap();
    let json_path = dag_dir(&common).join("index.json");
    let bin_path = dag_dir(&common).join("index.bin");
    fs::write(&json_path, serde_json::to_vec(&dag).unwrap()).unwrap();
    assert!(!bin_path.exists());

    // `load()` transparently reads legacy `index.json` when `index.bin` is absent.
    let loaded = KineticDag::load(&common).unwrap().unwrap();
    loaded.verify_integrity().unwrap();
    assert_eq!(loaded.nodes, dag.nodes);

    // `KineticDagView::open` returns `Ok(None)` when only legacy JSON exists.
    assert!(KineticDagView::open(&common).unwrap().is_none());

    // `save()` writes `index.bin` and removes stale `index.json`.
    loaded.save(&common).unwrap();
    assert!(bin_path.is_file());
    assert!(!json_path.exists());
    assert_eq!(
        KineticDagView::open(&common).unwrap().unwrap().node_count(),
        1
    );
}
