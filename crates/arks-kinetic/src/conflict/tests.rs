use super::rename::lookup_leaf_in_tree;
use super::*;
use arks_object::Signature;
use arks_store::MemoryObjectStore;

fn put_blob(store: &mut MemoryObjectStore, data: &[u8]) -> Oid {
    store
        .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, data))
        .expect("put blob")
}

fn put_flat_tree(store: &mut MemoryObjectStore, files: &[(&str, TreeMode, Oid)]) -> Oid {
    let mut root_files: Vec<TreeEntry> = Vec::new();
    let mut subdirs: BTreeMap<String, Vec<(String, TreeMode, Oid)>> = BTreeMap::new();
    for &(path, mode, oid) in files {
        if let Some((dir, rest)) = path.split_once('/') {
            subdirs
                .entry(dir.to_string())
                .or_default()
                .push((rest.to_string(), mode, oid));
        } else {
            root_files.push(TreeEntry {
                mode,
                name: path.to_string(),
                oid,
            });
        }
    }
    for (dir, children) in subdirs {
        let borrowed: Vec<(&str, TreeMode, Oid)> = children
            .iter()
            .map(|(p, m, o)| (p.as_str(), *m, *o))
            .collect();
        let sub_oid = put_flat_tree(store, &borrowed);
        root_files.push(TreeEntry {
            mode: TreeMode::Tree,
            name: dir,
            oid: sub_oid,
        });
    }
    let tree = Tree::new(root_files).expect("tree new");
    let payload = tree.encode().expect("tree encode");
    store
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, payload),
        )
        .expect("put tree")
}

fn put_commit(
    store: &mut MemoryObjectStore,
    tree: Oid,
    parents: Vec<Oid>,
    msg: &str,
    ts: i64,
) -> Oid {
    let sig = Signature {
        name: "arks-test".to_string(),
        email: "test@example.invalid".to_string(),
        timestamp: ts,
        timezone: "+0000".to_string(),
    };
    let commit = Commit {
        tree,
        parents,
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: format!("{msg}\n"),
    };
    let payload = commit.encode().expect("commit encode");
    store
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload),
        )
        .expect("put commit")
}

fn read_blob_at(store: &MemoryObjectStore, tree: Oid, path: &str) -> Option<(TreeMode, Vec<u8>)> {
    let (mode, oid) =
        lookup_leaf_in_tree(store, OidKind::Sha1, Some(tree), path).expect("lookup")?;
    let raw = store.get(&oid).expect("get blob");
    Some((mode, raw.payload))
}

#[test]
fn similarity_percent_boundary_and_determinism() {
    assert_eq!(similarity_percent(b"", b""), 100);
    assert_eq!(similarity_percent(b"abc\n", b""), 0);
    assert_eq!(similarity_percent(b"", b"abc\n"), 0);
    assert_eq!(similarity_percent(b"same\nfile\n", b"same\nfile\n"), 100);
    assert_eq!(
        similarity_percent(b"keep-or-del\n", b"file instead of dir\n"),
        0
    );

    // Long single-line file without `\n` exercises 64-byte chunking.
    let mut long_a = vec![b'x'; 192];
    let mut long_b = long_a.clone();
    for b in &mut long_b[128..] {
        *b = b'y';
    }
    assert_eq!(similarity_percent(&long_a, &long_b), 66);
    // Symmetric across arguments.
    assert_eq!(
        similarity_percent(&long_a, &long_b),
        similarity_percent(&long_b, &long_a)
    );
    // Duplicate lines never exceed 100%.
    long_a.clear();
    for _ in 0..10 {
        long_a.extend_from_slice(b"dup\n");
    }
    assert_eq!(similarity_percent(&long_a, b"dup\ndup\n"), 33);
}

#[test]
fn rename_modify_clean_both_sides_preserves_lazy_subtrees() {
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();

    let keep = put_blob(&mut store, b"untouched content\n");
    let base_a = put_blob(
        &mut store,
        b"line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n",
    );
    let ours_b = put_blob(
        &mut store,
        b"line1-ours\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n",
    );
    let theirs_a = put_blob(
        &mut store,
        b"line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8-theirs\n",
    );

    let t_base = put_flat_tree(
        &mut store,
        &[
            ("src/old.txt", TreeMode::File, base_a),
            ("untouched/keep.txt", TreeMode::File, keep),
        ],
    );
    let t_ours = put_flat_tree(
        &mut store,
        &[
            ("dst/new.txt", TreeMode::Executable, ours_b),
            ("untouched/keep.txt", TreeMode::File, keep),
        ],
    );
    let t_theirs = put_flat_tree(
        &mut store,
        &[
            ("src/old.txt", TreeMode::File, theirs_a),
            ("untouched/keep.txt", TreeMode::File, keep),
        ],
    );

    // Side 1 rename + edit + mode flip, Side 2 disjoint edit.
    let expr = ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs));
    let out = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &expr,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("merge");
    assert!(out.conflict_manifest.is_none());
    assert_eq!(out.detected_renames.len(), 1);
    assert_eq!(out.detected_renames[0].side, 1);
    assert_eq!(out.detected_renames[0].old_path, "src/old.txt");
    assert_eq!(out.detected_renames[0].new_path, "dst/new.txt");
    assert!(out.detected_renames[0].similarity_pct >= 50);
    assert!(out.auto_merged_paths.contains(&"dst/new.txt".to_string()));
    assert!(out.lazy_subtrees_skipped >= 1);
    assert!(read_blob_at(&store, out.git_tree_oid, "src/old.txt").is_none());
    let (mode, bytes) =
        read_blob_at(&store, out.git_tree_oid, "dst/new.txt").expect("dst/new.txt present");
    assert_eq!(mode, TreeMode::Executable);
    assert_eq!(
        bytes,
        b"line1-ours\nline2\nline3\nline4\nline5\nline6\nline7\nline8-theirs\n"
    );

    // Symmetric check: side 2 renames and side 1 modifies.
    let sym_expr = ConflictExpr::three_way(Some(t_base), Some(t_theirs), Some(t_ours));
    let sym_out = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &sym_expr,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("sym merge");
    assert!(sym_out.conflict_manifest.is_none());
    assert_eq!(sym_out.git_tree_oid, out.git_tree_oid);
    assert_eq!(sym_out.detected_renames[0].side, 2);
}

#[test]
fn rename_modify_conflict_emits_diff3_and_structured_kind() {
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();

    let base_b = put_blob(&mut store, b"l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n");
    let ours_b = put_blob(&mut store, b"l1\nl2-ours\nl3\nl4\nl5\nl6\nl7\nl8\n");
    let theirs_b = put_blob(&mut store, b"l1\nl2-theirs\nl3\nl4\nl5\nl6\nl7\nl8\n");

    let t_base = put_flat_tree(&mut store, &[("a.txt", TreeMode::File, base_b)]);
    let t_ours = put_flat_tree(&mut store, &[("b.txt", TreeMode::File, ours_b)]);
    let t_theirs = put_flat_tree(&mut store, &[("a.txt", TreeMode::File, theirs_b)]);

    let out = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("merge");
    let manifest = out.conflict_manifest.as_ref().expect("conflict expected");
    assert_eq!(manifest.paths.len(), 1);
    assert_eq!(manifest.paths[0].path, "b.txt");
    assert_eq!(manifest.paths[0].kind, "rename/modify");
    assert!(read_blob_at(&store, out.git_tree_oid, "a.txt").is_none());
    let (_, bytes) = read_blob_at(&store, out.git_tree_oid, "b.txt").expect("b.txt");
    let text = String::from_utf8(bytes).expect("utf8");
    assert!(text.contains("<<<<<<< ours"));
    assert!(text.contains("l2-ours"));
    assert!(text.contains("l2-theirs"));
    assert!(text.contains(">>>>>>> theirs"));
}

#[test]
fn rename_similarity_threshold_and_identical_rename_policies() {
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();

    // Low similarity (< 50%) is NOT treated as a rename.
    let base_low = put_blob(&mut store, b"alpha\nbeta\ngamma\ndelta\n");
    let ours_low = put_blob(&mut store, b"one\ntwo\nthree\nfour\n");
    let t_b0 = put_flat_tree(&mut store, &[("old.txt", TreeMode::File, base_low)]);
    let t_o0 = put_flat_tree(&mut store, &[("new.txt", TreeMode::File, ours_low)]);
    let low_out = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_b0), Some(t_o0), Some(t_b0)),
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("low sim merge");
    assert!(low_out.detected_renames.is_empty());

    // Identical rename + edit on both sides honors Accept vs Strict policy.
    let base_i = put_blob(&mut store, b"r1\nr2\nr3\nr4\nr5\nr6\n");
    let edited_i = put_blob(&mut store, b"r1-edit\nr2\nr3\nr4\nr5\nr6\n");
    let extra_o = put_blob(&mut store, b"o\n");
    let extra_t = put_blob(&mut store, b"t\n");
    let t_bi = put_flat_tree(&mut store, &[("a.txt", TreeMode::File, base_i)]);
    let t_oi = put_flat_tree(
        &mut store,
        &[
            ("b.txt", TreeMode::File, edited_i),
            ("o.txt", TreeMode::File, extra_o),
        ],
    );
    let t_ti = put_flat_tree(
        &mut store,
        &[
            ("b.txt", TreeMode::File, edited_i),
            ("t.txt", TreeMode::File, extra_t),
        ],
    );
    let expr_i = ConflictExpr::three_way(Some(t_bi), Some(t_oi), Some(t_ti));

    let accept_out = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &expr_i,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("accept merge");
    assert!(accept_out.conflict_manifest.is_none());
    assert!(read_blob_at(&store, accept_out.git_tree_oid, "a.txt").is_none());
    assert_eq!(
        read_blob_at(&store, accept_out.git_tree_oid, "b.txt")
            .expect("b.txt")
            .1,
        b"r1-edit\nr2\nr3\nr4\nr5\nr6\n"
    );

    let strict_out = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &expr_i,
        SameChangePolicy::Strict,
        &resolvers,
    )
    .expect("strict merge");
    let strict_manifest = strict_out
        .conflict_manifest
        .as_ref()
        .expect("Strict must flag identical non-base rename+edit");
    assert!(strict_manifest.paths.iter().any(|p| p.path == "b.txt"));
}

#[test]
fn rename_rename_one_to_two_two_to_one_and_rename_delete() {
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();

    // 1. rename/rename(1->2): A -> B (ours), A -> C (theirs).
    let a_blob = put_blob(&mut store, b"shared body\nline2\nline3\n");
    let t_base = put_flat_tree(&mut store, &[("a.txt", TreeMode::File, a_blob)]);
    let t_ours = put_flat_tree(&mut store, &[("b.txt", TreeMode::File, a_blob)]);
    let t_theirs = put_flat_tree(&mut store, &[("c.txt", TreeMode::File, a_blob)]);
    let out_12 = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("1->2 merge");
    let m12 = out_12.conflict_manifest.as_ref().expect("1->2 conflict");
    assert!(m12.paths.iter().any(|p| p.kind == "rename/rename(1->2)"));
    assert!(read_blob_at(&store, out_12.git_tree_oid, "a.txt").is_none());
    assert!(read_blob_at(&store, out_12.git_tree_oid, "b.txt").is_some());
    assert!(read_blob_at(&store, out_12.git_tree_oid, "c.txt").is_some());

    // 2. rename/rename(2->1): A -> X (ours), B -> X (theirs).
    let b1 = put_blob(&mut store, b"file-a-content\nline2\n");
    let b2 = put_blob(&mut store, b"file-b-content\nline2\n");
    let t_base21 = put_flat_tree(
        &mut store,
        &[("a.txt", TreeMode::File, b1), ("b.txt", TreeMode::File, b2)],
    );
    let t_ours21 = put_flat_tree(
        &mut store,
        &[("x.txt", TreeMode::File, b1), ("b.txt", TreeMode::File, b2)],
    );
    let t_theirs21 = put_flat_tree(
        &mut store,
        &[("a.txt", TreeMode::File, b1), ("x.txt", TreeMode::File, b2)],
    );
    let out_21 = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base21), Some(t_ours21), Some(t_theirs21)),
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("2->1 merge");
    let m21 = out_21.conflict_manifest.as_ref().expect("2->1 conflict");
    assert!(
        m21.paths
            .iter()
            .any(|p| p.path == "x.txt" && p.kind == "rename/rename(2->1)")
    );
    assert!(read_blob_at(&store, out_21.git_tree_oid, "a.txt").is_none());
    assert!(read_blob_at(&store, out_21.git_tree_oid, "b.txt").is_none());
    let (_, x_bytes) = read_blob_at(&store, out_21.git_tree_oid, "x.txt").expect("x.txt");
    let x_txt = String::from_utf8(x_bytes).expect("utf8");
    assert!(x_txt.contains("file-a-content"));
    assert!(x_txt.contains("file-b-content"));

    // 3. rename/delete (both directions).
    let empty = put_flat_tree(&mut store, &[]);
    let out_rd = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(empty)),
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("rename/delete");
    let mrd = out_rd.conflict_manifest.as_ref().expect("rd conflict");
    assert!(
        mrd.paths
            .iter()
            .any(|p| p.path == "b.txt" && p.kind == "rename/delete")
    );
    assert!(read_blob_at(&store, out_rd.git_tree_oid, "a.txt").is_none());
    assert!(read_blob_at(&store, out_rd.git_tree_oid, "b.txt").is_some());

    let out_rd_sym = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(empty), Some(t_ours)),
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("sym rename/delete");
    let mrd_sym = out_rd_sym
        .conflict_manifest
        .as_ref()
        .expect("sym rd conflict");
    assert!(
        mrd_sym
            .paths
            .iter()
            .any(|p| p.path == "b.txt" && p.kind == "rename/delete")
    );
}

#[test]
fn rename_file_dir_collisions_record_conflict_without_tree_error() {
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();
    let body = put_blob(&mut store, b"hello\nworld\n");
    let child = put_blob(&mut store, b"nested\n");

    // Case A: rename destination `collide` (file) collides with directory `collide/child.txt`.
    let t_base = put_flat_tree(&mut store, &[("a.txt", TreeMode::File, body)]);
    let t_ours = put_flat_tree(&mut store, &[("collide", TreeMode::File, body)]);
    let t_theirs = put_flat_tree(
        &mut store,
        &[
            ("a.txt", TreeMode::File, body),
            ("collide/child.txt", TreeMode::File, child),
        ],
    );
    let out_a = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("file/dir A must not fail Tree::new");
    let ma = out_a.conflict_manifest.as_ref().expect("file/dir conflict");
    assert!(
        ma.paths
            .iter()
            .any(|p| p.path == "collide" && p.kind == "file/dir")
    );

    // Case B: rename destination `collide/moved.txt` has parent prefix colliding with file `collide`.
    let t_ours_b = put_flat_tree(&mut store, &[("collide/moved.txt", TreeMode::File, body)]);
    let t_theirs_b = put_flat_tree(
        &mut store,
        &[
            ("a.txt", TreeMode::File, body),
            ("collide", TreeMode::File, child),
        ],
    );
    let out_b = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours_b), Some(t_theirs_b)),
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("file/dir B must not fail Tree::new");
    let mb = out_b.conflict_manifest.as_ref().expect("file/dir conflict");
    assert!(
        mb.paths
            .iter()
            .any(|p| p.path == "collide" && p.kind == "file/dir")
    );
}

#[test]
fn criss_cross_diamond_find_all_lcas_and_recursive_virtual_base_merge() {
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();

    let x0 = put_blob(&mut store, b"x0\n");
    let x1 = put_blob(&mut store, b"x1\n");
    let x2 = put_blob(&mut store, b"x2\n");
    let y0 = put_blob(&mut store, b"y0\n");
    let y1 = put_blob(&mut store, b"y1\n");
    let y2 = put_blob(&mut store, b"y2\n");
    let s0 = put_blob(&mut store, b"s1\ns2\ns3\n");
    let s_m1 = put_blob(&mut store, b"s1-m1\ns2\ns3\n");
    let s_m2 = put_blob(&mut store, b"s1\ns2\ns3-m2\n");

    let t_root = put_flat_tree(
        &mut store,
        &[
            ("x.txt", TreeMode::File, x0),
            ("y.txt", TreeMode::File, y0),
            ("shared.txt", TreeMode::File, s0),
        ],
    );
    let t_b1 = put_flat_tree(
        &mut store,
        &[
            ("x.txt", TreeMode::File, x1),
            ("y.txt", TreeMode::File, y0),
            ("shared.txt", TreeMode::File, s0),
        ],
    );
    let t_b2 = put_flat_tree(
        &mut store,
        &[
            ("x.txt", TreeMode::File, x0),
            ("y.txt", TreeMode::File, y1),
            ("shared.txt", TreeMode::File, s0),
        ],
    );
    let t_m1 = put_flat_tree(
        &mut store,
        &[
            ("x.txt", TreeMode::File, x2),
            ("y.txt", TreeMode::File, y1),
            ("shared.txt", TreeMode::File, s_m1),
        ],
    );
    let t_m2 = put_flat_tree(
        &mut store,
        &[
            ("x.txt", TreeMode::File, x1),
            ("y.txt", TreeMode::File, y2),
            ("shared.txt", TreeMode::File, s_m2),
        ],
    );

    let c_root = put_commit(&mut store, t_root, vec![], "root", 1_700_000_000);
    let c_b1 = put_commit(&mut store, t_b1, vec![c_root], "b1", 1_700_000_001);
    let c_b2 = put_commit(&mut store, t_b2, vec![c_root], "b2", 1_700_000_002);
    let c_m1 = put_commit(&mut store, t_m1, vec![c_b1, c_b2], "m1", 1_700_000_003);
    let c_m2 = put_commit(&mut store, t_m2, vec![c_b2, c_b1], "m2", 1_700_000_004);

    let lcas = find_all_lcas(&store, OidKind::Sha1, &c_m1, &c_m2).expect("find_all_lcas");
    let mut expected = vec![c_b1, c_b2];
    expected.sort_by_key(Oid::to_hex);
    assert_eq!(lcas, expected);

    let outcome = merge_commits_with_lcas(
        &mut store,
        ObjectFormat::Sha1,
        &c_m1,
        &c_m2,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("criss-cross merge");
    assert!(
        outcome.conflict_manifest.is_none(),
        "recursive virtual base must eliminate false criss-cross conflicts"
    );
    assert_eq!(
        read_blob_at(&store, outcome.git_tree_oid, "x.txt")
            .expect("x.txt")
            .1,
        b"x2\n"
    );
    assert_eq!(
        read_blob_at(&store, outcome.git_tree_oid, "y.txt")
            .expect("y.txt")
            .1,
        b"y2\n"
    );
    assert_eq!(
        read_blob_at(&store, outcome.git_tree_oid, "shared.txt")
            .expect("shared.txt")
            .1,
        b"s1-m1\ns2\ns3-m2\n"
    );

    // Unrelated roots (0 LCAs) merge cleanly for disjoint files.
    let solo_blob = put_blob(&mut store, b"solo\n");
    let t_other = put_flat_tree(&mut store, &[("solo.txt", TreeMode::File, solo_blob)]);
    let c_other = put_commit(&mut store, t_other, vec![], "unrelated", 1_700_000_010);
    assert!(
        find_all_lcas(&store, OidKind::Sha1, &c_root, &c_other)
            .expect("0 lcas")
            .is_empty()
    );
    let disjoint = merge_commits_with_lcas(
        &mut store,
        ObjectFormat::Sha1,
        &c_root,
        &c_other,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("unrelated merge");
    assert!(disjoint.conflict_manifest.is_none());
    assert!(read_blob_at(&store, disjoint.git_tree_oid, "solo.txt").is_some());
    assert!(read_blob_at(&store, disjoint.git_tree_oid, "x.txt").is_some());
}

#[test]
fn gitlink_merge_policy_fail_closed_vs_ancestor_fast_forward() {
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();
    let oid = |b: u8| Oid::from_hex(&format!("{b:02x}").repeat(20)).unwrap();
    let g1 = oid(0x01);
    let g2 = oid(0x02);
    let g3 = oid(0x03);
    let g2_div = oid(0x04);

    let t1 = put_flat_tree(&mut store, &[("apps/sub", TreeMode::Gitlink, g1)]);
    let t2 = put_flat_tree(&mut store, &[("apps/sub", TreeMode::Gitlink, g2)]);
    let t3 = put_flat_tree(&mut store, &[("apps/sub", TreeMode::Gitlink, g3)]);
    let t2_div = put_flat_tree(&mut store, &[("apps/sub", TreeMode::Gitlink, g2_div)]);

    let expr_linear = ConflictExpr::three_way(Some(t1), Some(t2), Some(t3));

    // Default policy fails closed with a structured conflict (`kind == "content"`).
    let fail_closed = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &expr_linear,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .expect("fail-closed gitlink merge");
    let m = fail_closed
        .conflict_manifest
        .as_ref()
        .expect("fail-closed must conflict");
    assert_eq!(m.paths[0].path, "apps/sub");
    assert_eq!(m.paths[0].kind, "content");

    // Ancestor fast-forward resolves `g1 -> g2 -> g3` cleanly to `g3`.
    let anc = |path: &str, older: &Oid, newer: &Oid| -> bool {
        if path != "apps/sub" {
            return false;
        }
        matches!(
            (*older, *newer),
            (a, b) if a == b
                || (a == g1 && (b == g2 || b == g3 || b == g2_div))
                || (a == g2 && b == g3)
        )
    };
    let ff = merge_trees_algebraic_with_gitlink_policy(
        &mut store,
        ObjectFormat::Sha1,
        &expr_linear,
        SameChangePolicy::Accept,
        &resolvers,
        GitlinkMergePolicy::AncestorFastForward,
        Some(&anc),
    )
    .expect("ff gitlink merge");
    assert!(ff.conflict_manifest.is_none());
    assert_eq!(
        lookup_leaf_in_tree(&store, OidKind::Sha1, Some(ff.git_tree_oid), "apps/sub").unwrap(),
        Some((TreeMode::Gitlink, g3))
    );

    // Divergent `g2` vs `g2_div` still fails closed under `AncestorFastForward`.
    let expr_div = ConflictExpr::three_way(Some(t1), Some(t2), Some(t2_div));
    let div_out = merge_trees_algebraic_with_gitlink_policy(
        &mut store,
        ObjectFormat::Sha1,
        &expr_div,
        SameChangePolicy::Accept,
        &resolvers,
        GitlinkMergePolicy::AncestorFastForward,
        Some(&anc),
    )
    .expect("divergent gitlink merge");
    let dm = div_out
        .conflict_manifest
        .as_ref()
        .expect("divergent gitlinks must fail closed");
    assert_eq!(dm.paths[0].path, "apps/sub");
    assert_eq!(dm.paths[0].kind, "content");
}
