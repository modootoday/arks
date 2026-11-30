//! Gate G57: `K-Merge` algebraic conflict lattice laws (10,000+ seeded checks),
//! deterministic rename/copy detection matrix with zero `.jjconflict-*` artifacts,
//! criss-cross multi-LCA virtual-base merges & rich conflict matrix, stock
//! `git merge-tree --write-tree` differential oracle, and `K-Flow` absorb safety
//! across CRLF, adjacent multi-hunk edits, renames, conflicts, and merge commits.
//!
//! Spec: `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` §4.

use arks_hash::ObjectFormat;
use arks_kinetic::absorb::{apply_absorb, plan_absorb, write_flat_tree};
use arks_kinetic::conflict::{
    ConflictExpr, EntryTerm, SameChangePolicy, find_all_lcas, merge_commits_with_lcas,
    merge_trees_algebraic,
};
use arks_kinetic::envelope::{ChangeUid, MutationCause, Visibility};
use arks_kinetic::resolvers::ResolverRegistry;
use arks_kinetic::store::{KineticCommitSpec, KineticStore};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::{MemoryObjectStore, ObjectStore, StoreError};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// Deterministic xorshift64 PRNG for repeatable seeded property tests.
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

fn canonical_multiset<T: Clone + Ord>(expr: &ConflictExpr<T>) -> (Vec<T>, Vec<T>) {
    let mut adds = expr.adds.clone();
    let mut removes = expr.removes.clone();
    adds.sort();
    removes.sort();
    (adds, removes)
}

type CanonicalEntryTerms = Vec<Option<(String, String)>>;

fn canonical_entry_multiset(
    expr: &ConflictExpr<Option<EntryTerm>>,
) -> (CanonicalEntryTerms, CanonicalEntryTerms) {
    let mut adds: Vec<Option<(String, String)>> = expr
        .adds
        .iter()
        .map(|opt| opt.as_ref().map(|t| (t.mode.clone(), t.oid.clone())))
        .collect();
    let mut removes: Vec<Option<(String, String)>> = expr
        .removes
        .iter()
        .map(|opt| opt.as_ref().map(|t| (t.mode.clone(), t.oid.clone())))
        .collect();
    adds.sort();
    removes.sort();
    (adds, removes)
}

fn sig(ts: i64) -> Signature {
    Signature {
        name: "G57 Tester".into(),
        email: "g57@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn init_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::create_dir_all(git_dir.join("refs/tags")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    Repository::open(&git_dir).unwrap()
}

fn put_blob_in<S>(store: &mut S, bytes: &[u8]) -> Oid
where
    S: ObjectStore<Error = StoreError>,
{
    store
        .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
        .unwrap()
}

fn put_tree_from_flat<S>(store: &mut S, flat: &BTreeMap<String, (TreeMode, Oid)>) -> Oid
where
    S: ObjectStore<Error = StoreError>,
{
    #[derive(Default)]
    struct DirNode {
        files: BTreeMap<String, (TreeMode, Oid)>,
        dirs: BTreeMap<String, DirNode>,
    }

    fn insert(node: &mut DirNode, parts: &[&str], val: (TreeMode, Oid)) {
        if let Some((first, rest)) = parts.split_first() {
            if rest.is_empty() {
                node.files.insert((*first).to_string(), val);
            } else {
                let child = node.dirs.entry((*first).to_string()).or_default();
                insert(child, rest, val);
            }
        }
    }

    fn write_node<S>(store: &mut S, node: &DirNode) -> Oid
    where
        S: ObjectStore<Error = StoreError>,
    {
        let mut entries = Vec::with_capacity(node.files.len() + node.dirs.len());
        for (name, &(mode, oid)) in &node.files {
            entries.push(TreeEntry {
                mode,
                name: name.clone(),
                oid,
            });
        }
        for (name, sub) in &node.dirs {
            let sub_oid = write_node(store, sub);
            entries.push(TreeEntry {
                mode: TreeMode::Tree,
                name: name.clone(),
                oid: sub_oid,
            });
        }
        let payload = Tree::new(entries).unwrap().encode().unwrap();
        store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, payload),
            )
            .unwrap()
    }

    let mut root = DirNode::default();
    for (path, &val) in flat {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if !parts.is_empty() {
            insert(&mut root, &parts, val);
        }
    }
    write_node(store, &root)
}

fn put_tree_files<S>(store: &mut S, files: &[(&str, TreeMode, &[u8])]) -> Oid
where
    S: ObjectStore<Error = StoreError>,
{
    let mut flat = BTreeMap::new();
    for &(path, mode, bytes) in files {
        let oid = put_blob_in(store, bytes);
        flat.insert(path.to_string(), (mode, oid));
    }
    put_tree_from_flat(store, &flat)
}

fn put_commit_in<S>(store: &mut S, tree: Oid, parents: Vec<Oid>, msg: &str, ts: i64) -> Oid
where
    S: ObjectStore<Error = StoreError>,
{
    let commit = Commit {
        tree,
        parents,
        author: sig(ts),
        committer: sig(ts),
        gpgsig: None,
        message: format!("{msg}\n"),
    };
    let payload = commit.encode().unwrap();
    store
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload),
        )
        .unwrap()
}

fn flatten_tree_in<S>(
    store: &S,
    oid_kind: OidKind,
    tree_oid: Oid,
) -> BTreeMap<String, (TreeMode, Oid)>
where
    S: ObjectStore<Error = StoreError>,
{
    fn walk<S>(
        store: &S,
        oid_kind: OidKind,
        tree_oid: Oid,
        prefix: &str,
        out: &mut BTreeMap<String, (TreeMode, Oid)>,
    ) where
        S: ObjectStore<Error = StoreError>,
    {
        let raw = store.get(&tree_oid).unwrap();
        assert_eq!(raw.kind, ObjectKind::Tree);
        let tree = Tree::decode(&raw.payload, oid_kind).unwrap();
        for entry in tree.entries {
            let full = if prefix.is_empty() {
                entry.name.clone()
            } else {
                format!("{prefix}/{}", entry.name)
            };
            if entry.mode.is_tree() {
                walk(store, oid_kind, entry.oid, &full, out);
            } else {
                out.insert(full, (entry.mode, entry.oid));
            }
        }
    }

    let mut out = BTreeMap::new();
    walk(store, oid_kind, tree_oid, "", &mut out);
    out
}

fn read_tree_blob<S>(
    store: &S,
    oid_kind: OidKind,
    tree_oid: Oid,
    path: &str,
) -> Option<(TreeMode, Vec<u8>)>
where
    S: ObjectStore<Error = StoreError>,
{
    let flat = flatten_tree_in(store, oid_kind, tree_oid);
    let (mode, oid) = flat.get(path).copied()?;
    let bytes = store.get(&oid).unwrap().payload;
    Some((mode, bytes))
}

fn assert_zero_jjconflict<S>(store: &S, oid_kind: OidKind, tree_oid: Oid)
where
    S: ObjectStore<Error = StoreError>,
{
    fn walk<S>(store: &S, oid_kind: OidKind, tree_oid: Oid, prefix: &str)
    where
        S: ObjectStore<Error = StoreError>,
    {
        let raw = store.get(&tree_oid).unwrap();
        assert_eq!(raw.kind, ObjectKind::Tree);
        let tree = Tree::decode(&raw.payload, oid_kind).unwrap();
        for entry in tree.entries {
            let full = if prefix.is_empty() {
                entry.name.clone()
            } else {
                format!("{prefix}/{}", entry.name)
            };
            assert!(
                !entry.name.starts_with(".jjconflict") && !entry.name.contains(".jjconflict"),
                "forbidden .jjconflict artifact found in Git tree at `{full}`"
            );
            if entry.mode.is_tree() {
                walk(store, oid_kind, entry.oid, &full);
            } else if entry.mode != TreeMode::Gitlink {
                assert!(
                    store.exists(&entry.oid).unwrap(),
                    "missing blob object {} at `{full}`",
                    entry.oid.to_hex()
                );
            }
        }
    }

    walk(store, oid_kind, tree_oid, "");
}

fn numbered_lines(tag: &str, count: usize) -> Vec<String> {
    (1..=count)
        .map(|i| format!("{tag}_line_{i:02}_payload_stable_context\n"))
        .collect()
}

fn join_lines(lines: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(line.as_bytes());
    }
    out
}

fn mk_kinetic_commit(
    repo: &mut Repository,
    kstore: &KineticStore,
    parents: Vec<Oid>,
    files: &[(&str, TreeMode, &[u8])],
    msg: &str,
    ts: i64,
) -> Oid {
    let mut flat = BTreeMap::new();
    for &(path, mode, bytes) in files {
        let oid = repo
            .store_mut()
            .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
            .unwrap();
        flat.insert(path.to_string(), (mode, oid));
    }
    let tree_oid = write_flat_tree(repo, ObjectFormat::Sha1, &flat).unwrap();
    let (oid, _) = kstore
        .create_kinetic_commit(
            repo,
            KineticCommitSpec {
                tree_oid,
                parents,
                author: sig(ts),
                committer: sig(ts),
                message: format!("{msg}\n"),
                change_uid: ChangeUid::generate(),
                predecessors: Vec::new(),
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    oid
}

fn read_commit_file(repo: &Repository, commit_oid: Oid, path: &str) -> Option<(TreeMode, Vec<u8>)> {
    let commit = Commit::decode(&repo.get_object(&commit_oid).unwrap().payload).unwrap();
    read_tree_blob(repo.store(), OidKind::Sha1, commit.tree, path)
}

#[test]
fn g57_algebraic_laws_10000_seeds() {
    let mut rng = XorShift64::new(0x57A1_6EB2_0001_0001);

    let gen_atom = |rng: &mut XorShift64| -> Option<u8> {
        let v = rng.next_usize(9);
        if v == 0 { None } else { Some((v - 1) as u8) }
    };

    let gen_expr = |rng: &mut XorShift64| -> ConflictExpr<Option<u8>> {
        let k = rng.next_usize(3);
        let mut adds = Vec::with_capacity(k + 1);
        let mut removes = Vec::with_capacity(k);
        for _ in 0..=k {
            adds.push(gen_atom(rng));
        }
        for _ in 0..k {
            removes.push(gen_atom(rng));
        }
        ConflictExpr::new(adds, removes).unwrap()
    };

    for seed in 0..10_000u64 {
        let b = gen_expr(&mut rng);
        let x = gen_expr(&mut rng);
        let y = gen_expr(&mut rng);
        let z = gen_expr(&mut rng);

        let sb = gen_atom(&mut rng);
        let sx = gen_atom(&mut rng);
        let rb = ConflictExpr::resolved(sb);
        let rx = ConflictExpr::resolved(sx);

        for policy in [SameChangePolicy::Accept, SameChangePolicy::Strict] {
            // 1. Commutativity: merge(B, X, Y) == merge(B, Y, X) as signed multisets.
            let m_xy = ConflictExpr::merge(&b, &x, &y).simplified(policy);
            let m_yx = ConflictExpr::merge(&b, &y, &x).simplified(policy);
            assert_eq!(m_xy.adds.len(), m_xy.removes.len() + 1);
            assert_eq!(
                canonical_multiset(&m_xy),
                canonical_multiset(&m_yx),
                "seed {seed} ({policy:?}): commutativity violated"
            );

            // 2. Associativity: merge(B, merge(B, X, Y), Z) == merge(B, X, merge(B, Y, Z)).
            let assoc_l =
                ConflictExpr::merge(&b, &ConflictExpr::merge(&b, &x, &y), &z).simplified(policy);
            let assoc_r =
                ConflictExpr::merge(&b, &x, &ConflictExpr::merge(&b, &y, &z)).simplified(policy);
            assert_eq!(assoc_l.adds.len(), assoc_l.removes.len() + 1);
            assert_eq!(
                canonical_multiset(&assoc_l),
                canonical_multiset(&assoc_r),
                "seed {seed} ({policy:?}): associativity violated"
            );

            // 3. Idempotency: merge(X, X, X) == X (and resolved(x) -> resolved(x)).
            let idem_multi = ConflictExpr::merge(&x, &x, &x).simplified(policy);
            assert_eq!(
                canonical_multiset(&idem_multi),
                canonical_multiset(&x.simplified(policy)),
                "seed {seed} ({policy:?}): multi-term idempotency violated"
            );
            assert_eq!(
                ConflictExpr::merge(&rx, &rx, &rx).simplified(policy),
                rx,
                "seed {seed} ({policy:?}): scalar idempotency violated"
            );

            // 4. Inverse / Revert cancellation: (X + Y - B) + (B - Y) == X.
            let reverted = ConflictExpr::merge(&b, &x, &y)
                .apply_delta(&y, &b)
                .simplified(policy);
            assert_eq!(
                canonical_multiset(&reverted),
                canonical_multiset(&x.simplified(policy)),
                "seed {seed} ({policy:?}): revert cancellation violated"
            );
        }

        // Under Accept, identical scalar sides collapse cleanly: merge(B, X, X) == resolved(X).
        assert_eq!(
            ConflictExpr::merge(&rb, &rx, &rx).simplified(SameChangePolicy::Accept),
            rx,
            "seed {seed}: Accept same-change idempotency violated"
        );

        // Under Strict, lossless cancellation holds even after intermediate simplification.
        let strict_assoc_l = ConflictExpr::merge(
            &b,
            &ConflictExpr::merge(&b, &x, &y).simplified(SameChangePolicy::Strict),
            &z,
        )
        .simplified(SameChangePolicy::Strict);
        let strict_assoc_r = ConflictExpr::merge(
            &b,
            &x,
            &ConflictExpr::merge(&b, &y, &z).simplified(SameChangePolicy::Strict),
        )
        .simplified(SameChangePolicy::Strict);
        assert_eq!(
            canonical_multiset(&strict_assoc_l),
            canonical_multiset(&strict_assoc_r),
            "seed {seed}: strict intermediate associativity violated"
        );
        let strict_reverted = ConflictExpr::merge(&b, &x, &y)
            .simplified(SameChangePolicy::Strict)
            .apply_delta(&y, &b)
            .simplified(SameChangePolicy::Strict);
        assert_eq!(
            canonical_multiset(&strict_reverted),
            canonical_multiset(&x.simplified(SameChangePolicy::Strict)),
            "seed {seed}: strict intermediate revert cancellation violated"
        );

        // 5. Exact policy law: when X == Y && X != B, Accept resolves to X while Strict
        // retains the multi-term conflict expression unresolved.
        let distinct_x = if sx == sb {
            match sb {
                None => Some(0),
                Some(v) => Some((v + 1) % 8),
            }
        } else {
            sx
        };
        let same_change = ConflictExpr::three_way(sb, distinct_x, distinct_x);
        assert_eq!(
            same_change.simplified(SameChangePolicy::Accept),
            ConflictExpr::resolved(distinct_x),
            "seed {seed}: Accept must collapse identical changes"
        );
        let strict_same = same_change.simplified(SameChangePolicy::Strict);
        assert!(
            !strict_same.is_resolved(),
            "seed {seed}: Strict must keep identical non-base changes unresolved"
        );
        assert_eq!(strict_same.adds, vec![distinct_x, distinct_x]);
        assert_eq!(strict_same.removes, vec![sb]);
    }

    // 100 seeded tree-level `merge_trees_algebraic` commutativity & revert-identity checks
    // over real `MemoryObjectStore` Git trees.
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();
    let paths = [
        "root.txt",
        "src/alpha.txt",
        "src/beta.txt",
        "pkg/sub/gamma.txt",
        "bin/run.sh",
    ];

    for seed in 0..100u64 {
        let mut base_flat = BTreeMap::new();
        let mut ours_flat = BTreeMap::new();
        let mut theirs_flat = BTreeMap::new();

        for (pidx, &path) in paths.iter().enumerate() {
            let tag = format!("t{seed}_p{pidx}");
            let base_lines = numbered_lines(&tag, 16);
            let base_bytes = join_lines(&base_lines);
            let base_oid = put_blob_in(&mut store, &base_bytes);
            let base_mode = if pidx == 4 {
                TreeMode::Executable
            } else {
                TreeMode::File
            };
            base_flat.insert(path.to_string(), (base_mode, base_oid));

            let mut apply_side = |side_tag: &str,
                                  flat: &mut BTreeMap<String, (TreeMode, Oid)>,
                                  rng: &mut XorShift64| {
                match rng.next_usize(7) {
                    0 => {
                        // Unchanged.
                        flat.insert(path.to_string(), (base_mode, base_oid));
                    }
                    1 => {
                        // Edit top line.
                        let mut lines = base_lines.clone();
                        lines[0] = format!("{tag}_{side_tag}_top_edit\n");
                        let oid = put_blob_in(&mut store, &join_lines(&lines));
                        flat.insert(path.to_string(), (base_mode, oid));
                    }
                    2 => {
                        // Edit bottom line (disjoint from top).
                        let mut lines = base_lines.clone();
                        lines[15] = format!("{tag}_{side_tag}_bottom_edit\n");
                        let oid = put_blob_in(&mut store, &join_lines(&lines));
                        flat.insert(path.to_string(), (base_mode, oid));
                    }
                    3 => {
                        // Edit middle line (potential overlap conflict).
                        let mut lines = base_lines.clone();
                        lines[7] = format!("{tag}_{side_tag}_mid_edit\n");
                        let oid = put_blob_in(&mut store, &join_lines(&lines));
                        flat.insert(path.to_string(), (base_mode, oid));
                    }
                    4 => {
                        // Identical shared edit across both sides.
                        let mut lines = base_lines.clone();
                        lines[4] = format!("{tag}_shared_edit\n");
                        let oid = put_blob_in(&mut store, &join_lines(&lines));
                        flat.insert(path.to_string(), (base_mode, oid));
                    }
                    5 => {
                        // Mode flip only.
                        let flipped = if base_mode == TreeMode::File {
                            TreeMode::Executable
                        } else {
                            TreeMode::File
                        };
                        flat.insert(path.to_string(), (flipped, base_oid));
                    }
                    _ => {
                        // Delete path.
                    }
                }
            };

            apply_side("ours", &mut ours_flat, &mut rng);
            apply_side("theirs", &mut theirs_flat, &mut rng);
        }

        // Occasionally add a clean rename/modify on `src/alpha.txt` to test rename commutativity.
        if seed % 5 == 0 {
            let tag = format!("t{seed}_p1");
            let mut ours_lines = numbered_lines(&tag, 16);
            ours_lines[0] = format!("{tag}_ren_top\n");
            let ours_oid = put_blob_in(&mut store, &join_lines(&ours_lines));
            ours_flat.remove("src/alpha.txt");
            ours_flat.insert(
                "src/alpha_renamed.txt".to_string(),
                (TreeMode::File, ours_oid),
            );

            let mut theirs_lines = numbered_lines(&tag, 16);
            theirs_lines[15] = format!("{tag}_mod_bottom\n");
            let theirs_oid = put_blob_in(&mut store, &join_lines(&theirs_lines));
            theirs_flat.insert("src/alpha.txt".to_string(), (TreeMode::File, theirs_oid));
        }

        let t_b = put_tree_from_flat(&mut store, &base_flat);
        let t_x = put_tree_from_flat(&mut store, &ours_flat);
        let t_y = put_tree_from_flat(&mut store, &theirs_flat);

        let expr_xy = ConflictExpr::three_way(Some(t_b), Some(t_x), Some(t_y));
        let expr_yx = ConflictExpr::three_way(Some(t_b), Some(t_y), Some(t_x));

        let out_xy = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &expr_xy,
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        let out_yx = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &expr_yx,
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();

        assert_zero_jjconflict(&store, OidKind::Sha1, out_xy.git_tree_oid);
        assert_zero_jjconflict(&store, OidKind::Sha1, out_yx.git_tree_oid);

        assert_eq!(
            out_xy.conflict_manifest.is_some(),
            out_yx.conflict_manifest.is_some(),
            "seed {seed}: conflict presence must be commutative"
        );
        match (&out_xy.conflict_manifest, &out_yx.conflict_manifest) {
            (None, None) => {
                assert_eq!(
                    out_xy.git_tree_oid, out_yx.git_tree_oid,
                    "seed {seed}: clean tree merge must produce identical Git tree OID"
                );
            }
            (Some(m_xy), Some(m_yx)) => {
                let map_xy: BTreeMap<&str, (&str, _)> = m_xy
                    .paths
                    .iter()
                    .map(|p| {
                        (
                            p.path.as_str(),
                            (p.kind.as_str(), canonical_entry_multiset(&p.expr)),
                        )
                    })
                    .collect();
                let map_yx: BTreeMap<&str, (&str, _)> = m_yx
                    .paths
                    .iter()
                    .map(|p| {
                        (
                            p.path.as_str(),
                            (p.kind.as_str(), canonical_entry_multiset(&p.expr)),
                        )
                    })
                    .collect();
                assert_eq!(
                    map_xy, map_yx,
                    "seed {seed}: conflicted path multisets must be commutative"
                );
            }
            _ => unreachable!(),
        }

        // Tree-level revert identity: merge(B, X, Y) + (B - Y) == X even when conflicted.
        let revert_expr = expr_xy.apply_delta(
            &ConflictExpr::resolved(Some(t_y)),
            &ConflictExpr::resolved(Some(t_b)),
        );
        let rev_out = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &revert_expr,
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert!(
            rev_out.conflict_manifest.is_none(),
            "seed {seed}: reverted tree must be conflict-free"
        );
        assert_eq!(
            rev_out.git_tree_oid, t_x,
            "seed {seed}: tree revert identity must recover exact original tree OID"
        );
    }
}

#[test]
fn g57_rename_and_copy_matrix_zero_jjconflict() {
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();

    let base_a_lines = numbered_lines("alpha_file", 20);
    let base_a_bytes = join_lines(&base_a_lines);
    let base_b_lines = numbered_lines("beta_file", 20);
    let base_b_bytes = join_lines(&base_b_lines);

    // ~75-85% similarity helper: edit 3 lines out of 20 (17/20 unchanged lines).
    let edit_top = |orig: &[String], marker: &str| -> Vec<u8> {
        let mut l = orig.to_vec();
        l[0] = format!("{marker}_top_01\n");
        l[1] = format!("{marker}_top_02\n");
        l[2] = format!("{marker}_top_03\n");
        join_lines(&l)
    };
    let edit_bottom = |orig: &[String], marker: &str| -> Vec<u8> {
        let mut l = orig.to_vec();
        l[17] = format!("{marker}_bot_18\n");
        l[18] = format!("{marker}_bot_19\n");
        l[19] = format!("{marker}_bot_20\n");
        join_lines(&l)
    };
    let edit_mid = |orig: &[String], marker: &str| -> Vec<u8> {
        let mut l = orig.to_vec();
        l[8] = format!("{marker}_mid_09\n");
        l[9] = format!("{marker}_mid_10\n");
        l[10] = format!("{marker}_mid_11\n");
        join_lines(&l)
    };

    // 1a. rename/modify (exact 100% OID rename, clean merge).
    {
        let mod_bytes = edit_bottom(&base_a_lines, "theirs_exact");
        let t_base = put_tree_files(
            &mut store,
            &[("src/orig.txt", TreeMode::File, &base_a_bytes)],
        );
        let t_ours = put_tree_files(
            &mut store,
            &[("dst/moved.txt", TreeMode::File, &base_a_bytes)],
        );
        let t_theirs = put_tree_files(&mut store, &[("src/orig.txt", TreeMode::File, &mod_bytes)]);

        let out = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(&store, OidKind::Sha1, out.git_tree_oid);
        assert!(
            out.conflict_manifest.is_none(),
            "exact rename/modify must merge cleanly: {:?}",
            out.conflict_manifest
        );
        assert!(read_tree_blob(&store, OidKind::Sha1, out.git_tree_oid, "src/orig.txt").is_none());
        let (mode, bytes) =
            read_tree_blob(&store, OidKind::Sha1, out.git_tree_oid, "dst/moved.txt").unwrap();
        assert_eq!(mode, TreeMode::File);
        assert_eq!(bytes, mod_bytes);

        // Symmetric direction (theirs renames, ours modifies) yields the exact same tree OID.
        let out_rev = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_theirs), Some(t_ours)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(&store, OidKind::Sha1, out_rev.git_tree_oid);
        assert!(out_rev.conflict_manifest.is_none());
        assert_eq!(out_rev.git_tree_oid, out.git_tree_oid);
    }

    // 1b. rename/modify (~75% similarity modified rename, clean disjoint edits).
    {
        let ours_bytes = edit_top(&base_a_lines, "ours_sim");
        let theirs_bytes = edit_bottom(&base_a_lines, "theirs_sim");
        let mut expected_lines = base_a_lines.clone();
        expected_lines[0] = "ours_sim_top_01\n".into();
        expected_lines[1] = "ours_sim_top_02\n".into();
        expected_lines[2] = "ours_sim_top_03\n".into();
        expected_lines[17] = "theirs_sim_bot_18\n".into();
        expected_lines[18] = "theirs_sim_bot_19\n".into();
        expected_lines[19] = "theirs_sim_bot_20\n".into();
        let expected_bytes = join_lines(&expected_lines);

        let t_base = put_tree_files(
            &mut store,
            &[("src/orig.txt", TreeMode::File, &base_a_bytes)],
        );
        let t_ours = put_tree_files(
            &mut store,
            &[("dst/moved.txt", TreeMode::File, &ours_bytes)],
        );
        let t_theirs = put_tree_files(
            &mut store,
            &[("src/orig.txt", TreeMode::File, &theirs_bytes)],
        );

        let out = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(&store, OidKind::Sha1, out.git_tree_oid);
        assert!(
            out.conflict_manifest.is_none(),
            "disjoint ~75% rename/modify must merge cleanly: {:?}",
            out.conflict_manifest
        );
        assert!(read_tree_blob(&store, OidKind::Sha1, out.git_tree_oid, "src/orig.txt").is_none());
        let (_, bytes) =
            read_tree_blob(&store, OidKind::Sha1, out.git_tree_oid, "dst/moved.txt").unwrap();
        assert_eq!(bytes, expected_bytes);
    }

    // 2. rename/modify with overlapping edits -> diff3 markers at new path, old path deleted.
    {
        let ours_bytes = edit_mid(&base_a_lines, "ours_conflict");
        let theirs_bytes = edit_mid(&base_a_lines, "theirs_conflict");

        let t_base = put_tree_files(
            &mut store,
            &[("src/orig.txt", TreeMode::File, &base_a_bytes)],
        );
        let t_ours = put_tree_files(
            &mut store,
            &[("dst/moved.txt", TreeMode::File, &ours_bytes)],
        );
        let t_theirs = put_tree_files(
            &mut store,
            &[("src/orig.txt", TreeMode::File, &theirs_bytes)],
        );

        let out = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(&store, OidKind::Sha1, out.git_tree_oid);
        let manifest = out
            .conflict_manifest
            .as_ref()
            .expect("overlapping rename/modify must record conflict");
        assert!(
            manifest.paths.iter().any(|p| p.path == "dst/moved.txt"),
            "conflict must be recorded at destination path, got: {:?}",
            manifest.paths
        );
        assert!(read_tree_blob(&store, OidKind::Sha1, out.git_tree_oid, "src/orig.txt").is_none());
        let (_, bytes) =
            read_tree_blob(&store, OidKind::Sha1, out.git_tree_oid, "dst/moved.txt").unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.contains("<<<<<<<"), "missing diff3 ours marker");
        assert!(text.contains("|||||||"), "missing diff3 base marker");
        assert!(text.contains("======="), "missing diff3 separator");
        assert!(text.contains(">>>>>>>"), "missing diff3 theirs marker");
        assert!(text.contains("ours_conflict_mid_10"));
        assert!(text.contains("theirs_conflict_mid_10"));
    }

    // 3. rename/rename(1->2): A -> B vs A -> C (both exact 100% AND ~75% similarity).
    for (label, ours_bytes, theirs_bytes) in [
        ("exact", base_a_bytes.clone(), base_a_bytes.clone()),
        (
            "similar",
            edit_top(&base_a_lines, "rr12_ours"),
            edit_bottom(&base_a_lines, "rr12_theirs"),
        ),
    ] {
        let t_base = put_tree_files(&mut store, &[("a.txt", TreeMode::File, &base_a_bytes)]);
        let t_ours = put_tree_files(&mut store, &[("b.txt", TreeMode::File, &ours_bytes)]);
        let t_theirs = put_tree_files(&mut store, &[("c.txt", TreeMode::File, &theirs_bytes)]);

        let out = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(&store, OidKind::Sha1, out.git_tree_oid);
        let manifest = out
            .conflict_manifest
            .as_ref()
            .unwrap_or_else(|| panic!("rename/rename(1->2) [{label}] must record conflict"));
        assert!(
            manifest
                .paths
                .iter()
                .any(|p| p.kind == "rename/rename(1->2)"),
            "rename/rename(1->2) [{label}] missing expected kind, got: {:?}",
            manifest.paths
        );
        let flat = flatten_tree_in(&store, OidKind::Sha1, out.git_tree_oid);
        assert!(
            !flat.contains_key("a.txt"),
            "old path a.txt should not remain in rename/rename(1->2) [{label}]"
        );
    }

    // 4. rename/rename(2->1): A -> X vs B -> X (both exact 100% AND ~75% similarity).
    for (label, ours_x, theirs_x) in [
        ("exact", base_a_bytes.clone(), base_b_bytes.clone()),
        (
            "similar",
            edit_top(&base_a_lines, "rr21_ours"),
            edit_top(&base_b_lines, "rr21_theirs"),
        ),
    ] {
        let t_base = put_tree_files(
            &mut store,
            &[
                ("a.txt", TreeMode::File, &base_a_bytes),
                ("b.txt", TreeMode::File, &base_b_bytes),
            ],
        );
        let t_ours = put_tree_files(
            &mut store,
            &[
                ("x.txt", TreeMode::File, &ours_x),
                ("b.txt", TreeMode::File, &base_b_bytes),
            ],
        );
        let t_theirs = put_tree_files(
            &mut store,
            &[
                ("a.txt", TreeMode::File, &base_a_bytes),
                ("x.txt", TreeMode::File, &theirs_x),
            ],
        );

        let out = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(&store, OidKind::Sha1, out.git_tree_oid);
        let manifest = out
            .conflict_manifest
            .as_ref()
            .unwrap_or_else(|| panic!("rename/rename(2->1) [{label}] must record conflict"));
        assert!(
            manifest
                .paths
                .iter()
                .any(|p| p.kind == "rename/rename(2->1)"),
            "rename/rename(2->1) [{label}] missing expected kind, got: {:?}",
            manifest.paths
        );
        let flat = flatten_tree_in(&store, OidKind::Sha1, out.git_tree_oid);
        assert!(
            flat.contains_key("x.txt"),
            "destination x.txt must be materialized in rename/rename(2->1) [{label}]"
        );
    }

    // 5. rename/delete: A -> B vs delete A (exact, ~75% similarity, and reversed sides).
    for (label, renamed_bytes, ours_renames) in [
        ("exact_ours_renames", base_a_bytes.clone(), true),
        (
            "similar_ours_renames",
            edit_top(&base_a_lines, "rd_sim"),
            true,
        ),
        ("exact_theirs_renames", base_a_bytes.clone(), false),
    ] {
        let t_base = put_tree_files(&mut store, &[("a.txt", TreeMode::File, &base_a_bytes)]);
        let t_renamed = put_tree_files(&mut store, &[("b.txt", TreeMode::File, &renamed_bytes)]);
        let t_deleted = put_tree_files(&mut store, &[]);

        let (t_ours, t_theirs) = if ours_renames {
            (t_renamed, t_deleted)
        } else {
            (t_deleted, t_renamed)
        };
        let out = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(&store, OidKind::Sha1, out.git_tree_oid);
        let manifest = out
            .conflict_manifest
            .as_ref()
            .unwrap_or_else(|| panic!("rename/delete [{label}] must record conflict"));
        assert!(
            manifest.paths.iter().any(|p| p.kind == "rename/delete"),
            "rename/delete [{label}] missing expected kind, got: {:?}",
            manifest.paths
        );
        let flat = flatten_tree_in(&store, OidKind::Sha1, out.git_tree_oid);
        assert!(
            !flat.contains_key("a.txt"),
            "deleted source a.txt must not remain in rename/delete [{label}]"
        );
        let (_, mat_bytes) =
            read_tree_blob(&store, OidKind::Sha1, out.git_tree_oid, "b.txt").unwrap();
        assert_eq!(mat_bytes, renamed_bytes);
    }

    // 6. Identical rename A -> B on both sides with disjoint edits -> clean auto-merge at B.
    {
        let ours_bytes = edit_top(&base_a_lines, "same_ren_ours");
        let theirs_bytes = edit_bottom(&base_a_lines, "same_ren_theirs");
        let mut expected_lines = base_a_lines.clone();
        expected_lines[0] = "same_ren_ours_top_01\n".into();
        expected_lines[1] = "same_ren_ours_top_02\n".into();
        expected_lines[2] = "same_ren_ours_top_03\n".into();
        expected_lines[17] = "same_ren_theirs_bot_18\n".into();
        expected_lines[18] = "same_ren_theirs_bot_19\n".into();
        expected_lines[19] = "same_ren_theirs_bot_20\n".into();
        let expected_bytes = join_lines(&expected_lines);

        let t_base = put_tree_files(
            &mut store,
            &[("old/doc.txt", TreeMode::File, &base_a_bytes)],
        );
        let t_ours = put_tree_files(&mut store, &[("new/doc.txt", TreeMode::File, &ours_bytes)]);
        let t_theirs = put_tree_files(
            &mut store,
            &[("new/doc.txt", TreeMode::File, &theirs_bytes)],
        );

        let out = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(&store, OidKind::Sha1, out.git_tree_oid);
        assert!(
            out.conflict_manifest.is_none(),
            "identical rename with disjoint edits must merge cleanly: {:?}",
            out.conflict_manifest
        );
        assert!(read_tree_blob(&store, OidKind::Sha1, out.git_tree_oid, "old/doc.txt").is_none());
        let (_, bytes) =
            read_tree_blob(&store, OidKind::Sha1, out.git_tree_oid, "new/doc.txt").unwrap();
        assert_eq!(bytes, expected_bytes);
    }

    // 7. Rename colliding with directory `dir/file` -> `file/dir` conflict without panic.
    for (label, ours_renames) in [
        ("ours_renames_to_dir", true),
        ("theirs_renames_to_dir", false),
    ] {
        let t_base = put_tree_files(&mut store, &[("orig.txt", TreeMode::File, &base_a_bytes)]);
        let t_ren_to_file = put_tree_files(&mut store, &[("dir", TreeMode::File, &base_a_bytes)]);
        let t_add_dir = put_tree_files(
            &mut store,
            &[
                ("orig.txt", TreeMode::File, &base_a_bytes),
                ("dir/file.txt", TreeMode::File, b"nested child\n"),
            ],
        );
        let (t_ours, t_theirs) = if ours_renames {
            (t_ren_to_file, t_add_dir)
        } else {
            (t_add_dir, t_ren_to_file)
        };

        let out = merge_trees_algebraic(
            &mut store,
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(&store, OidKind::Sha1, out.git_tree_oid);
        let manifest = out
            .conflict_manifest
            .as_ref()
            .unwrap_or_else(|| panic!("rename file/dir collision [{label}] must record conflict"));
        assert!(
            manifest.paths.iter().any(|p| p.kind == "file/dir"),
            "rename file/dir collision [{label}] missing `file/dir` kind, got: {:?}",
            manifest.paths
        );
    }
}

#[test]
fn g57_crisscross_multi_lca_and_rich_conflict_matrix() {
    let mut store = MemoryObjectStore::new();
    let resolvers = ResolverRegistry::default();

    // 1. Classic 2-LCA criss-cross DAG:
    //    root -> A, B -> C = merge(A, B) + c.txt, D = merge(B, A) + d.txt
    let t_root = put_tree_files(
        &mut store,
        &[
            ("a.txt", TreeMode::File, b"base\n"),
            ("b.txt", TreeMode::File, b"base\n"),
        ],
    );
    let t_a = put_tree_files(
        &mut store,
        &[
            ("a.txt", TreeMode::File, b"from-A\n"),
            ("b.txt", TreeMode::File, b"base\n"),
        ],
    );
    let t_b = put_tree_files(
        &mut store,
        &[
            ("a.txt", TreeMode::File, b"base\n"),
            ("b.txt", TreeMode::File, b"from-B\n"),
        ],
    );
    let t_c = put_tree_files(
        &mut store,
        &[
            ("a.txt", TreeMode::File, b"from-A\n"),
            ("b.txt", TreeMode::File, b"from-B\n"),
            ("c.txt", TreeMode::File, b"c\n"),
        ],
    );
    let t_d = put_tree_files(
        &mut store,
        &[
            ("a.txt", TreeMode::File, b"from-A\n"),
            ("b.txt", TreeMode::File, b"from-B\n"),
            ("d.txt", TreeMode::File, b"d\n"),
        ],
    );

    let c_root = put_commit_in(&mut store, t_root, vec![], "root", 100);
    let c_a = put_commit_in(&mut store, t_a, vec![c_root], "A", 101);
    let c_b = put_commit_in(&mut store, t_b, vec![c_root], "B", 102);
    let c_c = put_commit_in(&mut store, t_c, vec![c_a, c_b], "C", 103);
    let c_d = put_commit_in(&mut store, t_d, vec![c_b, c_a], "D", 104);

    let lcas = find_all_lcas(&store, OidKind::Sha1, &c_c, &c_d).unwrap();
    let lcas_rev = find_all_lcas(&store, OidKind::Sha1, &c_d, &c_c).unwrap();
    let mut expected_lcas = vec![c_a, c_b];
    expected_lcas.sort_by_key(Oid::to_hex);
    assert_eq!(lcas, expected_lcas, "must return exact sorted 2 LCAs");
    assert_eq!(lcas_rev, expected_lcas, "LCA discovery must be symmetric");

    let out_cd = merge_commits_with_lcas(
        &mut store,
        ObjectFormat::Sha1,
        &c_c,
        &c_d,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .unwrap();
    assert_zero_jjconflict(&store, OidKind::Sha1, out_cd.git_tree_oid);
    assert!(
        out_cd.conflict_manifest.is_none(),
        "criss-cross merge(C, D) must be clean: {:?}",
        out_cd.conflict_manifest
    );
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, out_cd.git_tree_oid, "a.txt")
            .unwrap()
            .1,
        b"from-A\n"
    );
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, out_cd.git_tree_oid, "b.txt")
            .unwrap()
            .1,
        b"from-B\n"
    );
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, out_cd.git_tree_oid, "c.txt")
            .unwrap()
            .1,
        b"c\n"
    );
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, out_cd.git_tree_oid, "d.txt")
            .unwrap()
            .1,
        b"d\n"
    );

    let out_dc = merge_commits_with_lcas(
        &mut store,
        ObjectFormat::Sha1,
        &c_d,
        &c_c,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .unwrap();
    assert!(out_dc.conflict_manifest.is_none());
    assert_eq!(out_dc.git_tree_oid, out_cd.git_tree_oid);

    // 2. Criss-cross where C2 modifies `a.txt` further while D keeps A's `a.txt` -> clean merge taking C2.
    let t_c2 = put_tree_files(
        &mut store,
        &[
            ("a.txt", TreeMode::File, b"from-A-then-C2\n"),
            ("b.txt", TreeMode::File, b"from-B\n"),
            ("c.txt", TreeMode::File, b"c2\n"),
        ],
    );
    let c_c2 = put_commit_in(&mut store, t_c2, vec![c_a, c_b], "C2", 105);
    assert_eq!(
        find_all_lcas(&store, OidKind::Sha1, &c_c2, &c_d).unwrap(),
        expected_lcas
    );
    let out_c2d = merge_commits_with_lcas(
        &mut store,
        ObjectFormat::Sha1,
        &c_c2,
        &c_d,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .unwrap();
    assert_zero_jjconflict(&store, OidKind::Sha1, out_c2d.git_tree_oid);
    assert!(
        out_c2d.conflict_manifest.is_none(),
        "criss-cross C2 vs D must cleanly take C2's edit on a.txt: {:?}",
        out_c2d.conflict_manifest
    );
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, out_c2d.git_tree_oid, "a.txt")
            .unwrap()
            .1,
        b"from-A-then-C2\n"
    );
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, out_c2d.git_tree_oid, "b.txt")
            .unwrap()
            .1,
        b"from-B\n"
    );
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, out_c2d.git_tree_oid, "c.txt")
            .unwrap()
            .1,
        b"c2\n"
    );
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, out_c2d.git_tree_oid, "d.txt")
            .unwrap()
            .1,
        b"d\n"
    );

    // 3. Ancestor (fast-forward) and disjoint-root LCA edge cases.
    assert_eq!(
        find_all_lcas(&store, OidKind::Sha1, &c_a, &c_c).unwrap(),
        vec![c_a]
    );
    let ff = merge_commits_with_lcas(
        &mut store,
        ObjectFormat::Sha1,
        &c_a,
        &c_c,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .unwrap();
    assert!(ff.conflict_manifest.is_none());
    assert_eq!(ff.git_tree_oid, t_c);

    let t_r1 = put_tree_files(&mut store, &[("r1.txt", TreeMode::File, b"root1\n")]);
    let t_r2 = put_tree_files(&mut store, &[("r2.txt", TreeMode::File, b"root2\n")]);
    let c_r1 = put_commit_in(&mut store, t_r1, vec![], "R1", 200);
    let c_r2 = put_commit_in(&mut store, t_r2, vec![], "R2", 201);
    assert!(
        find_all_lcas(&store, OidKind::Sha1, &c_r1, &c_r2)
            .unwrap()
            .is_empty()
    );
    let disj = merge_commits_with_lcas(
        &mut store,
        ObjectFormat::Sha1,
        &c_r1,
        &c_r2,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .unwrap();
    assert!(disj.conflict_manifest.is_none());
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, disj.git_tree_oid, "r1.txt")
            .unwrap()
            .1,
        b"root1\n"
    );
    assert_eq!(
        read_tree_blob(&store, OidKind::Sha1, disj.git_tree_oid, "r2.txt")
            .unwrap()
            .1,
        b"root2\n"
    );

    // 4. Exhaustive rich conflict matrix: file/dir, mode flip (100644 <-> 100755),
    //    symlink (120000), submodule gitlink (160000), binary blobs, under both Accept & Strict.
    let sub_a = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
    let sub_b = Oid::from_hex("2222222222222222222222222222222222222222").unwrap();
    let sub_c = Oid::from_hex("3333333333333333333333333333333333333333").unwrap();

    let bin_base = put_blob_in(&mut store, b"\x00\xffBIN_BASE\x01");
    let bin_ours = put_blob_in(&mut store, b"\x00\xffBIN_OURS\x02");
    let bin_theirs = put_blob_in(&mut store, b"\x00\xffBIN_THEIRS\x03");

    let sym_base = put_blob_in(&mut store, b"target-v1");
    let sym_ours = put_blob_in(&mut store, b"target-v2");
    let sym_theirs = put_blob_in(&mut store, b"target-v3");

    let mode_same_blob = put_blob_in(&mut store, b"#!/bin/sh\necho same\n");
    let mode_add_blob = put_blob_in(&mut store, b"#!/bin/sh\necho add\n");
    let fvd_file_blob = put_blob_in(&mut store, b"file beats dir\n");
    let fvd_child_blob = put_blob_in(&mut store, b"dir child\n");

    let mut base_rich = BTreeMap::new();
    base_rich.insert("bin.dat".into(), (TreeMode::File, bin_base));
    base_rich.insert("sym".into(), (TreeMode::Symlink, sym_base));
    base_rich.insert("submod".into(), (TreeMode::Gitlink, sub_a));
    base_rich.insert("submod_clean".into(), (TreeMode::Gitlink, sub_a));
    base_rich.insert("chmod_same.sh".into(), (TreeMode::File, mode_same_blob));

    let mut ours_rich = BTreeMap::new();
    ours_rich.insert("bin.dat".into(), (TreeMode::File, bin_ours));
    ours_rich.insert("sym".into(), (TreeMode::Symlink, sym_ours));
    ours_rich.insert("submod".into(), (TreeMode::Gitlink, sub_b));
    ours_rich.insert("submod_clean".into(), (TreeMode::Gitlink, sub_b));
    ours_rich.insert(
        "chmod_same.sh".into(),
        (TreeMode::Executable, mode_same_blob),
    );
    ours_rich.insert("mode_clash.sh".into(), (TreeMode::File, mode_add_blob));
    ours_rich.insert("fvd".into(), (TreeMode::File, fvd_file_blob));

    let mut theirs_rich = BTreeMap::new();
    theirs_rich.insert("bin.dat".into(), (TreeMode::File, bin_theirs));
    theirs_rich.insert("sym".into(), (TreeMode::Symlink, sym_theirs));
    theirs_rich.insert("submod".into(), (TreeMode::Gitlink, sub_c));
    theirs_rich.insert("submod_clean".into(), (TreeMode::Gitlink, sub_a));
    theirs_rich.insert(
        "chmod_same.sh".into(),
        (TreeMode::Executable, mode_same_blob),
    );
    theirs_rich.insert(
        "mode_clash.sh".into(),
        (TreeMode::Executable, mode_add_blob),
    );
    theirs_rich.insert("fvd/child.txt".into(), (TreeMode::File, fvd_child_blob));

    let t_rich_base = put_tree_from_flat(&mut store, &base_rich);
    let t_rich_ours = put_tree_from_flat(&mut store, &ours_rich);
    let t_rich_theirs = put_tree_from_flat(&mut store, &theirs_rich);
    let rich_expr =
        ConflictExpr::three_way(Some(t_rich_base), Some(t_rich_ours), Some(t_rich_theirs));

    let out_accept = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &rich_expr,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .unwrap();
    assert_zero_jjconflict(&store, OidKind::Sha1, out_accept.git_tree_oid);
    let m_accept = out_accept.conflict_manifest.as_ref().unwrap();
    let kinds_accept: BTreeMap<&str, &str> = m_accept
        .paths
        .iter()
        .map(|p| (p.path.as_str(), p.kind.as_str()))
        .collect();
    assert_eq!(kinds_accept.get("fvd"), Some(&"file/dir"));
    assert_eq!(kinds_accept.get("mode_clash.sh"), Some(&"mode"));
    assert_eq!(kinds_accept.get("sym"), Some(&"content"));
    assert_eq!(kinds_accept.get("submod"), Some(&"content"));
    assert_eq!(kinds_accept.get("bin.dat"), Some(&"content"));
    assert!(!kinds_accept.contains_key("chmod_same.sh"));
    assert!(!kinds_accept.contains_key("submod_clean"));

    let flat_accept = flatten_tree_in(&store, OidKind::Sha1, out_accept.git_tree_oid);
    assert_eq!(
        flat_accept.get("chmod_same.sh"),
        Some(&(TreeMode::Executable, mode_same_blob))
    );
    assert_eq!(
        flat_accept.get("submod_clean"),
        Some(&(TreeMode::Gitlink, sub_b))
    );
    assert_eq!(flat_accept.get("submod").unwrap().0, TreeMode::Gitlink);
    assert_eq!(flat_accept.get("sym").unwrap().0, TreeMode::Symlink);
    let (_, mat_bin) =
        read_tree_blob(&store, OidKind::Sha1, out_accept.git_tree_oid, "bin.dat").unwrap();
    assert!(
        !mat_bin.windows(7).any(|w| w == b"<<<<<<<"),
        "binary blob must never receive text diff3 markers"
    );

    // Under Strict, identical mode flip `chmod_same.sh` stays conflicted.
    let out_strict = merge_trees_algebraic(
        &mut store,
        ObjectFormat::Sha1,
        &rich_expr,
        SameChangePolicy::Strict,
        &resolvers,
    )
    .unwrap();
    assert_zero_jjconflict(&store, OidKind::Sha1, out_strict.git_tree_oid);
    let m_strict = out_strict.conflict_manifest.as_ref().unwrap();
    assert!(
        m_strict.paths.iter().any(|p| p.path == "chmod_same.sh"),
        "Strict policy must retain identical mode flip as conflicted"
    );

    // 5. Nested conflict propagation: merging a conflicted commit with another branch
    //    must preserve a single clean conflict layer (zero nested marker explosion).
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let n_base = mk_kinetic_commit(
        &mut repo,
        &kstore,
        vec![],
        &[
            ("shared.txt", TreeMode::File, b"top\nbase\nbottom\n"),
            ("other.txt", TreeMode::File, b"other_base\n"),
        ],
        "nested base",
        300,
    );
    let n_a = mk_kinetic_commit(
        &mut repo,
        &kstore,
        vec![n_base],
        &[
            ("shared.txt", TreeMode::File, b"top\nbranch_a\nbottom\n"),
            ("other.txt", TreeMode::File, b"other_base\n"),
        ],
        "branch a",
        301,
    );
    let n_b = mk_kinetic_commit(
        &mut repo,
        &kstore,
        vec![n_base],
        &[
            ("shared.txt", TreeMode::File, b"top\nbranch_b\nbottom\n"),
            ("other.txt", TreeMode::File, b"other_base\n"),
        ],
        "branch b",
        302,
    );
    let n_c = mk_kinetic_commit(
        &mut repo,
        &kstore,
        vec![n_b],
        &[
            ("shared.txt", TreeMode::File, b"top\nbranch_b\nbottom\n"),
            ("other.txt", TreeMode::File, b"other_from_c\n"),
        ],
        "branch c",
        303,
    );

    let (conf_ab, env_ab, _) = kstore
        .rebase_commit_algebraic(
            &mut repo,
            &n_a,
            &n_base,
            &n_b,
            "dev",
            MutationCause::Rebase,
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
    assert!(env_ab.has_conflicts());

    let (prop_abc, env_abc, outcome_abc) = kstore
        .rebase_commit_algebraic(
            &mut repo,
            &conf_ab,
            &n_b,
            &n_c,
            "dev",
            MutationCause::Rebase,
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
    assert_zero_jjconflict(repo.store(), OidKind::Sha1, outcome_abc.git_tree_oid);
    assert!(env_abc.has_conflicts());
    let prop_manifest = outcome_abc.conflict_manifest.as_ref().unwrap();
    assert_eq!(prop_manifest.paths.len(), 1);
    assert_eq!(prop_manifest.paths[0].path, "shared.txt");
    assert_eq!(prop_manifest.paths[0].expr.adds.len(), 2);
    assert_eq!(prop_manifest.paths[0].expr.removes.len(), 1);

    assert_eq!(
        read_commit_file(&repo, prop_abc, "other.txt").unwrap().1,
        b"other_from_c\n"
    );
    let (_, shared_bytes) = read_commit_file(&repo, prop_abc, "shared.txt").unwrap();
    let shared_text = std::str::from_utf8(&shared_bytes).unwrap();
    assert_eq!(
        shared_text.matches("<<<<<<<").count(),
        1,
        "propagated conflict must not produce nested diff3 markers: {shared_text}"
    );
}

fn git_supports_merge_tree_write_tree() -> bool {
    let Ok(out) = Command::new("git").arg("--version").output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(ver) = text.split_whitespace().nth(2) else {
        return false;
    };
    let mut nums = ver.split('.');
    let major: u32 = nums.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = nums.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    major > 2 || (major == 2 && minor >= 38)
}

#[test]
fn g57_stock_git_merge_tree_differential_oracle() {
    if !git_supports_merge_tree_write_tree() {
        return;
    }

    let dir = TempDir::new().unwrap();
    let init = Command::new("git")
        .args(["init", "--quiet", "-b", "main"])
        .current_dir(dir.path())
        .output()
        .expect("spawn git init");
    assert!(
        init.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let mut repo = Repository::open(dir.path().join(".git")).unwrap();
    let resolvers = ResolverRegistry::default();
    let mut rng = XorShift64::new(0x5700_6170_0000_0001);

    for seed in 0..30u64 {
        let mut base_flat = BTreeMap::new();
        let mut ours_flat = BTreeMap::new();
        let mut theirs_flat = BTreeMap::new();

        // Untouched anchor files in base directories prevent optional directory-rename shifts.
        let anchor_src = put_blob_in(
            repo.store_mut(),
            format!("src_anchor_seed_{seed}\n").as_bytes(),
        );
        let anchor_pkg = put_blob_in(
            repo.store_mut(),
            format!("pkg_anchor_seed_{seed}\n").as_bytes(),
        );
        for flat in [&mut base_flat, &mut ours_flat, &mut theirs_flat] {
            flat.insert("src/anchor.txt".into(), (TreeMode::File, anchor_src));
            flat.insert("pkg/sub/anchor.txt".into(), (TreeMode::File, anchor_pkg));
        }

        // 1. `src/alpha.txt`: rotate between disjoint edits, exact rename/modify, and ~85% rename/modify.
        let alpha_tag = format!("oracle_s{seed}_alpha");
        let alpha_base_lines = numbered_lines(&alpha_tag, 20);
        let alpha_base_oid = put_blob_in(repo.store_mut(), &join_lines(&alpha_base_lines));
        base_flat.insert("src/alpha.txt".into(), (TreeMode::File, alpha_base_oid));

        match seed % 3 {
            0 => {
                let mut o = alpha_base_lines.clone();
                o[0] = format!("{alpha_tag}_ours_l1\n");
                o[1] = format!("{alpha_tag}_ours_l2\n");
                let mut t = alpha_base_lines.clone();
                t[18] = format!("{alpha_tag}_theirs_l19\n");
                t[19] = format!("{alpha_tag}_theirs_l20\n");
                let o_oid = put_blob_in(repo.store_mut(), &join_lines(&o));
                let t_oid = put_blob_in(repo.store_mut(), &join_lines(&t));
                ours_flat.insert("src/alpha.txt".into(), (TreeMode::File, o_oid));
                theirs_flat.insert("src/alpha.txt".into(), (TreeMode::File, t_oid));
            }
            1 => {
                // Exact 100% rename on ours + bottom edit on theirs.
                let mut t = alpha_base_lines.clone();
                t[17] = format!("{alpha_tag}_theirs_exact_18\n");
                t[18] = format!("{alpha_tag}_theirs_exact_19\n");
                let t_oid = put_blob_in(repo.store_mut(), &join_lines(&t));
                ours_flat.insert(
                    format!("moved/alpha_exact_{seed}.txt"),
                    (TreeMode::File, alpha_base_oid),
                );
                theirs_flat.insert("src/alpha.txt".into(), (TreeMode::File, t_oid));
            }
            _ => {
                // ~85% modified rename on theirs + disjoint bottom edit on ours.
                let mut t = alpha_base_lines.clone();
                t[0] = format!("{alpha_tag}_theirs_ren_01\n");
                t[1] = format!("{alpha_tag}_theirs_ren_02\n");
                let mut o = alpha_base_lines.clone();
                o[17] = format!("{alpha_tag}_ours_mod_18\n");
                o[18] = format!("{alpha_tag}_ours_mod_19\n");
                let o_oid = put_blob_in(repo.store_mut(), &join_lines(&o));
                let t_oid = put_blob_in(repo.store_mut(), &join_lines(&t));
                ours_flat.insert("src/alpha.txt".into(), (TreeMode::File, o_oid));
                theirs_flat.insert(
                    format!("moved/alpha_sim_{seed}.txt"),
                    (TreeMode::File, t_oid),
                );
            }
        }

        // 2. `pkg/sub/beta.txt`: deletions, mode flips, or nested rename/modify.
        let beta_tag = format!("oracle_s{seed}_beta");
        let beta_base_lines = numbered_lines(&beta_tag, 20);
        let beta_base_oid = put_blob_in(repo.store_mut(), &join_lines(&beta_base_lines));
        base_flat.insert("pkg/sub/beta.txt".into(), (TreeMode::File, beta_base_oid));

        match rng.next_usize(4) {
            0 => {
                // Ours deletes, theirs keeps unchanged.
                theirs_flat.insert("pkg/sub/beta.txt".into(), (TreeMode::File, beta_base_oid));
            }
            1 => {
                // Theirs deletes, ours keeps unchanged.
                ours_flat.insert("pkg/sub/beta.txt".into(), (TreeMode::File, beta_base_oid));
            }
            2 => {
                // Ours flips executable + edits top; theirs edits bottom.
                let mut o = beta_base_lines.clone();
                o[1] = format!("{beta_tag}_ours_exec_02\n");
                let mut t = beta_base_lines.clone();
                t[18] = format!("{beta_tag}_theirs_bot_19\n");
                let o_oid = put_blob_in(repo.store_mut(), &join_lines(&o));
                let t_oid = put_blob_in(repo.store_mut(), &join_lines(&t));
                ours_flat.insert("pkg/sub/beta.txt".into(), (TreeMode::Executable, o_oid));
                theirs_flat.insert("pkg/sub/beta.txt".into(), (TreeMode::File, t_oid));
            }
            _ => {
                // Ours renames with 1-line edit; theirs edits bottom lines.
                let mut o = beta_base_lines.clone();
                o[0] = format!("{beta_tag}_ours_ren_01\n");
                let mut t = beta_base_lines.clone();
                t[17] = format!("{beta_tag}_theirs_mod_18\n");
                t[18] = format!("{beta_tag}_theirs_mod_19\n");
                let o_oid = put_blob_in(repo.store_mut(), &join_lines(&o));
                let t_oid = put_blob_in(repo.store_mut(), &join_lines(&t));
                ours_flat.insert(
                    format!("pkg/renamed/beta_{seed}.txt"),
                    (TreeMode::File, o_oid),
                );
                theirs_flat.insert("pkg/sub/beta.txt".into(), (TreeMode::File, t_oid));
            }
        }

        // 3. `scripts/tool.sh`: executable mode flip on one side + text edit on the other.
        let tool_tag = format!("oracle_s{seed}_tool");
        let tool_base_lines = numbered_lines(&tool_tag, 16);
        let tool_base_oid = put_blob_in(repo.store_mut(), &join_lines(&tool_base_lines));
        let start_mode = if seed % 2 == 0 {
            TreeMode::File
        } else {
            TreeMode::Executable
        };
        let flipped_mode = if start_mode == TreeMode::File {
            TreeMode::Executable
        } else {
            TreeMode::File
        };
        let mut tool_mod = tool_base_lines.clone();
        tool_mod[13] = format!("{tool_tag}_mod_14\n");
        let tool_mod_oid = put_blob_in(repo.store_mut(), &join_lines(&tool_mod));
        base_flat.insert("scripts/tool.sh".into(), (start_mode, tool_base_oid));
        if rng.next_usize(2) == 0 {
            ours_flat.insert("scripts/tool.sh".into(), (flipped_mode, tool_base_oid));
            theirs_flat.insert("scripts/tool.sh".into(), (start_mode, tool_mod_oid));
        } else {
            ours_flat.insert("scripts/tool.sh".into(), (start_mode, tool_mod_oid));
            theirs_flat.insert("scripts/tool.sh".into(), (flipped_mode, tool_base_oid));
        }

        // 4. Deleting the sole file in a nested directory must prune the empty tree.
        if seed % 2 == 0 {
            let drop_oid = put_blob_in(
                repo.store_mut(),
                format!("ephemeral_seed_{seed}\n").as_bytes(),
            );
            base_flat.insert("dropdir/nested/only.txt".into(), (TreeMode::File, drop_oid));
            theirs_flat.insert("dropdir/nested/only.txt".into(), (TreeMode::File, drop_oid));
        }

        // 5. Additions in nested directories (plus occasional identical add/add).
        let o_add_oid = put_blob_in(
            repo.store_mut(),
            format!("ours_new_file_seed_{seed}\n").as_bytes(),
        );
        let t_add_oid = put_blob_in(
            repo.store_mut(),
            format!("theirs_new_file_seed_{seed}\n").as_bytes(),
        );
        let o_add_mode = if rng.next_usize(2) == 0 {
            TreeMode::File
        } else {
            TreeMode::Executable
        };
        let t_add_mode = if rng.next_usize(2) == 0 {
            TreeMode::File
        } else {
            TreeMode::Executable
        };
        ours_flat.insert(format!("added/ours/f_{seed}.txt"), (o_add_mode, o_add_oid));
        theirs_flat.insert(
            format!("added/theirs/f_{seed}.txt"),
            (t_add_mode, t_add_oid),
        );
        if seed % 5 == 0 {
            let shared_oid = put_blob_in(
                repo.store_mut(),
                format!("identical_add_seed_{seed}\n").as_bytes(),
            );
            ours_flat.insert("added/shared.txt".into(), (TreeMode::File, shared_oid));
            theirs_flat.insert("added/shared.txt".into(), (TreeMode::File, shared_oid));
        }

        let t_base = put_tree_from_flat(repo.store_mut(), &base_flat);
        let t_ours = put_tree_from_flat(repo.store_mut(), &ours_flat);
        let t_theirs = put_tree_from_flat(repo.store_mut(), &theirs_flat);

        let ts = 10_000 + (seed as i64) * 10;
        let c_base = put_commit_in(repo.store_mut(), t_base, vec![], &format!("b{seed}"), ts);
        let c_ours = put_commit_in(
            repo.store_mut(),
            t_ours,
            vec![c_base],
            &format!("o{seed}"),
            ts + 1,
        );
        let c_theirs = put_commit_in(
            repo.store_mut(),
            t_theirs,
            vec![c_base],
            &format!("t{seed}"),
            ts + 2,
        );

        let git_out = Command::new("git")
            .args([
                "-c",
                "merge.renormalize=false",
                "merge-tree",
                "--write-tree",
                "--no-messages",
                &c_ours.to_hex(),
                &c_theirs.to_hex(),
            ])
            .current_dir(dir.path())
            .output()
            .expect("spawn git merge-tree");
        assert!(
            git_out.status.success(),
            "seed {seed}: stock git merge-tree unexpectedly conflicted or failed: stdout={} stderr={}",
            String::from_utf8_lossy(&git_out.stdout),
            String::from_utf8_lossy(&git_out.stderr)
        );
        let git_stdout = String::from_utf8_lossy(&git_out.stdout);
        let git_tree_hex = git_stdout.lines().next().unwrap().trim();
        let git_tree_oid = Oid::from_hex(git_tree_hex).unwrap();

        let tree_outcome = merge_trees_algebraic(
            repo.store_mut(),
            ObjectFormat::Sha1,
            &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert_zero_jjconflict(repo.store(), OidKind::Sha1, tree_outcome.git_tree_oid);
        assert!(
            tree_outcome.conflict_manifest.is_none(),
            "seed {seed}: merge_trees_algebraic conflicted where stock git merged cleanly: {:?}",
            tree_outcome.conflict_manifest
        );
        assert_eq!(
            tree_outcome.git_tree_oid, git_tree_oid,
            "seed {seed}: merge_trees_algebraic tree OID diverged from stock git merge-tree"
        );

        let commit_outcome = merge_commits_with_lcas(
            repo.store_mut(),
            ObjectFormat::Sha1,
            &c_ours,
            &c_theirs,
            SameChangePolicy::Accept,
            &resolvers,
        )
        .unwrap();
        assert!(commit_outcome.conflict_manifest.is_none());
        assert_eq!(
            commit_outcome.git_tree_oid, git_tree_oid,
            "seed {seed}: merge_commits_with_lcas tree OID diverged from stock git merge-tree"
        );
    }
}

fn assert_all_crlf(bytes: &[u8]) {
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            assert!(
                idx > 0 && bytes[idx - 1] == b'\r',
                "found bare LF without preceding CR at byte offset {idx}"
            );
        }
    }
}

#[test]
fn g57_absorb_edge_cases_renames_crlf_conflicts_and_merges() {
    let resolvers = ResolverRegistry::default();

    // 1. CRLF file preserving `\r\n` cleanly across 2 commits + working draft.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![],
            &[("win.txt", TreeMode::File, b"header\r\nmiddle\r\nfooter\r\n")],
            "base",
            1,
        );
        let c0 = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[(
                "win.txt",
                TreeMode::File,
                b"header\r\nc0_a\r\nc0_b\r\nmiddle\r\nfooter\r\n",
            )],
            "c0",
            2,
        );
        let c1 = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![c0],
            &[(
                "win.txt",
                TreeMode::File,
                b"header\r\nc0_a\r\nc0_b\r\nmiddle\r\nc1_a\r\nc1_b\r\nfooter\r\n",
            )],
            "c1",
            3,
        );
        let draft = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![c1],
            &[(
                "win.txt",
                TreeMode::File,
                b"header\r\nc0_a_fix\r\nc0_b\r\nmiddle\r\nc1_a\r\nc1_b_fix\r\nfooter\r\n",
            )],
            "draft",
            4,
        );
        let draft_tree = Commit::decode(&repo.get_object(&draft).unwrap().payload)
            .unwrap()
            .tree;
        let plan = plan_absorb(&repo, &kstore, Some(base), &[c0, c1], draft_tree).unwrap();
        assert_eq!(plan.absorbed.len(), 2);
        assert!(plan.unattributed.is_empty());

        let out = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0, c1],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
        let new_c0 = out.rewritten.iter().find(|(o, _, _)| *o == c0).unwrap().1;
        let new_c1 = out.rewritten.iter().find(|(o, _, _)| *o == c1).unwrap().1;

        let b_c0 = read_commit_file(&repo, new_c0, "win.txt").unwrap().1;
        let b_c1 = read_commit_file(&repo, new_c1, "win.txt").unwrap().1;
        let b_tip = read_commit_file(&repo, out.new_tip_oid, "win.txt")
            .unwrap()
            .1;
        assert_all_crlf(&b_c0);
        assert_all_crlf(&b_c1);
        assert_all_crlf(&b_tip);
        assert_eq!(b_c0, b"header\r\nc0_a_fix\r\nc0_b\r\nmiddle\r\nfooter\r\n");
        assert_eq!(
            b_c1,
            b"header\r\nc0_a_fix\r\nc0_b\r\nmiddle\r\nc1_a\r\nc1_b_fix\r\nfooter\r\n"
        );
        assert_eq!(b_tip, b_c1);
    }

    // 2. Adjacent multi-hunk edits targeting different stack commits:
    //    (a) tightly adjacent separate hunks route cleanly with offset shifting;
    //    (b) single contiguous hunk spanning adjacent c0 + c1 lines stays unattributed.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![],
            &[("adj.txt", TreeMode::File, b"top\nbottom\n")],
            "base",
            10,
        );
        let c0 = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[("adj.txt", TreeMode::File, b"top\nc0_1\nc0_2\nbottom\n")],
            "c0",
            11,
        );
        let c1 = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![c0],
            &[(
                "adj.txt",
                TreeMode::File,
                b"top\nc0_1\nc0_2\nc1_1\nc1_2\nbottom\n",
            )],
            "c1",
            12,
        );

        // (b) Contiguous hunk spanning adjacent c0_2 and c1_1 -> fail-closed unattributed.
        let draft_span = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![c1],
            &[(
                "adj.txt",
                TreeMode::File,
                b"top\nc0_1\nc0_2_edit\nc1_1_edit\nc1_2\nbottom\n",
            )],
            "draft span",
            13,
        );
        let span_tree = Commit::decode(&repo.get_object(&draft_span).unwrap().payload)
            .unwrap()
            .tree;
        let span_plan = plan_absorb(&repo, &kstore, Some(base), &[c0, c1], span_tree).unwrap();
        assert!(span_plan.absorbed.is_empty());
        assert_eq!(span_plan.unattributed.len(), 1);
        let span_out = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0, c1],
            draft_span,
            "dev",
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
        assert!(span_out.rewritten.is_empty());
        assert_eq!(span_out.new_tip_oid, draft_span);

        // (a) Tightly adjacent separate hunks (separated only by `c0_2`) with line expansion.
        let draft_sep = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![c1],
            &[(
                "adj.txt",
                TreeMode::File,
                b"top\nc0_1a\nc0_1b\nc0_1c\nc0_2\nc1_1_fix\nc1_2\nbottom\n",
            )],
            "draft sep",
            14,
        );
        let sep_out = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0, c1],
            draft_sep,
            "dev",
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
        assert_eq!(sep_out.plan.absorbed.len(), 2);
        assert!(sep_out.plan.unattributed.is_empty());
        let new_c0 = sep_out
            .rewritten
            .iter()
            .find(|(o, _, _)| *o == c0)
            .unwrap()
            .1;
        let new_c1 = sep_out
            .rewritten
            .iter()
            .find(|(o, _, _)| *o == c1)
            .unwrap()
            .1;
        assert_eq!(
            read_commit_file(&repo, new_c0, "adj.txt").unwrap().1,
            b"top\nc0_1a\nc0_1b\nc0_1c\nc0_2\nbottom\n"
        );
        assert_eq!(
            read_commit_file(&repo, new_c1, "adj.txt").unwrap().1,
            b"top\nc0_1a\nc0_1b\nc0_1c\nc0_2\nc1_1_fix\nc1_2\nbottom\n"
        );
        assert_eq!(
            read_commit_file(&repo, sep_out.new_tip_oid, "adj.txt")
                .unwrap()
                .1,
            b"top\nc0_1a\nc0_1b\nc0_1c\nc0_2\nc1_1_fix\nc1_2\nbottom\n"
        );
    }

    // 3. File renamed in stack commit -> edits in `@` safely handled without data loss.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base_lines = numbered_lines("ren_absorb", 12);
        let base_bytes = join_lines(&base_lines);
        let mut c0_lines = base_lines.clone();
        c0_lines.push("c0_added_after_rename\n".into());
        let c0_bytes = join_lines(&c0_lines);

        let mut draft_lines = c0_lines.clone();
        draft_lines[4] = "ren_absorb_line_05_draft_edit\n".into();
        draft_lines[12] = "c0_added_after_rename_fixed\n".into();
        let draft_bytes = join_lines(&draft_lines);

        let base = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![],
            &[("legacy.txt", TreeMode::File, &base_bytes)],
            "base",
            20,
        );
        let c0 = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[("renamed.txt", TreeMode::File, &c0_bytes)],
            "c0 rename",
            21,
        );
        let draft = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![c0],
            &[("renamed.txt", TreeMode::File, &draft_bytes)],
            "draft edits renamed",
            22,
        );
        let draft_tree = Commit::decode(&repo.get_object(&draft).unwrap().payload)
            .unwrap()
            .tree;
        let plan = plan_absorb(&repo, &kstore, Some(base), &[c0], draft_tree).unwrap();
        assert!(
            plan.absorbed.len() + plan.unattributed.len() >= 1,
            "edits to renamed file must be accounted for in absorb plan"
        );

        let out = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
        let tip_commit =
            Commit::decode(&repo.get_object(&out.new_tip_oid).unwrap().payload).unwrap();
        assert_zero_jjconflict(repo.store(), OidKind::Sha1, tip_commit.tree);
        assert!(
            read_commit_file(&repo, out.new_tip_oid, "legacy.txt").is_none(),
            "old path legacy.txt must not reappear in final draft"
        );
        assert_eq!(
            read_commit_file(&repo, out.new_tip_oid, "renamed.txt")
                .unwrap()
                .1,
            draft_bytes,
            "final draft must preserve exact renamed.txt content"
        );
    }

    // 4. Stack commit with unresolved `conflict_ref` -> conflicted path left unattributed
    //    and conflict manifest preserved across absorb & restack.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![],
            &[
                ("conflicted.txt", TreeMode::File, b"l1\nbase\nl3\n"),
                ("clean_c0.txt", TreeMode::File, b"h\nf\n"),
                ("clean_c1.txt", TreeMode::File, b"h\nf\n"),
            ],
            "base",
            30,
        );
        let trunk = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[
                ("conflicted.txt", TreeMode::File, b"l1\ntrunk\nl3\n"),
                ("clean_c0.txt", TreeMode::File, b"h\nf\n"),
                ("clean_c1.txt", TreeMode::File, b"h\nf\n"),
            ],
            "trunk",
            31,
        );
        let c0_orig = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[
                ("conflicted.txt", TreeMode::File, b"l1\nbase\nl3\n"),
                ("clean_c0.txt", TreeMode::File, b"h\nc0_val\nf\n"),
                ("clean_c1.txt", TreeMode::File, b"h\nf\n"),
            ],
            "c0",
            32,
        );
        let c1_orig = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![c0_orig],
            &[
                ("conflicted.txt", TreeMode::File, b"l1\nfeat\nl3\n"),
                ("clean_c0.txt", TreeMode::File, b"h\nc0_val\nf\n"),
                ("clean_c1.txt", TreeMode::File, b"h\nc1_val\nf\n"),
            ],
            "c1",
            33,
        );

        let (c0_r, e0_r, _) = kstore
            .rebase_commit_algebraic(
                &mut repo,
                &c0_orig,
                &base,
                &trunk,
                "dev",
                MutationCause::Rebase,
                SameChangePolicy::Accept,
                &resolvers,
                true,
            )
            .unwrap();
        assert!(!e0_r.has_conflicts());

        let (c1_conf, e1_conf, _) = kstore
            .rebase_commit_algebraic(
                &mut repo,
                &c1_orig,
                &c0_orig,
                &c0_r,
                "dev",
                MutationCause::Restack,
                SameChangePolicy::Accept,
                &resolvers,
                true,
            )
            .unwrap();
        assert!(e1_conf.has_conflicts());

        let conf_orig_text = String::from_utf8(
            read_commit_file(&repo, c1_conf, "conflicted.txt")
                .unwrap()
                .1,
        )
        .unwrap();
        assert!(
            conf_orig_text.contains("\nfeat\n"),
            "conflicted.txt must contain c1_conf's conflict side: {conf_orig_text}"
        );
        let conf_draft_bytes = conf_orig_text
            .replacen("\nfeat\n", "\nfeat_draft_edit\n", 1)
            .into_bytes();

        let draft = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![c1_conf],
            &[
                ("conflicted.txt", TreeMode::File, &conf_draft_bytes),
                ("clean_c0.txt", TreeMode::File, b"h\nc0_val_fix\nf\n"),
                ("clean_c1.txt", TreeMode::File, b"h\nc1_val_fix\nf\n"),
            ],
            "draft over conflict",
            34,
        );
        let draft_tree = Commit::decode(&repo.get_object(&draft).unwrap().payload)
            .unwrap()
            .tree;
        let plan = plan_absorb(&repo, &kstore, Some(trunk), &[c0_r, c1_conf], draft_tree).unwrap();
        assert!(
            !plan.absorbed.iter().any(|h| h.path == "conflicted.txt"),
            "conflicted path must never be absorbed: {:?}",
            plan.absorbed
        );
        assert!(
            plan.unattributed.iter().any(|h| h.path == "conflicted.txt"),
            "conflicted path must be left unattributed: {:?}",
            plan.unattributed
        );
        assert!(
            plan.absorbed
                .iter()
                .any(|h| h.path == "clean_c0.txt" && h.target_commit_oid == c0_r.to_hex()),
            "clean hunk in non-conflicted c0 must still be attributed"
        );

        let out = apply_absorb(
            &mut repo,
            &kstore,
            Some(trunk),
            &[c0_r, c1_conf],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
        let new_c0 = out.rewritten.iter().find(|(o, _, _)| *o == c0_r).unwrap().1;
        let new_c1 = out
            .rewritten
            .iter()
            .find(|(o, _, _)| *o == c1_conf)
            .map(|(_, n, _)| *n)
            .unwrap_or(c1_conf);
        assert_eq!(
            read_commit_file(&repo, new_c0, "clean_c0.txt").unwrap().1,
            b"h\nc0_val_fix\nf\n"
        );
        let env_c1 = kstore.get_envelope(&new_c1).unwrap().unwrap();
        let cid = env_c1
            .conflict_ref
            .as_deref()
            .expect("conflict_ref must be preserved on conflicted stack commit");
        let manifest = kstore.get_conflict_manifest(cid).unwrap();
        assert!(
            manifest.paths.iter().any(|p| p.path == "conflicted.txt"),
            "preserved conflict manifest must still list conflicted.txt"
        );
    }

    // 5. Multi-parent merge commit in stack -> left unattributed & secondary parents preserved.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![],
            &[
                ("a.txt", TreeMode::File, b"a_base\n"),
                ("m.txt", TreeMode::File, b"m_base\n"),
            ],
            "base",
            40,
        );
        let c0 = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[
                ("a.txt", TreeMode::File, b"a_base\na_c0\n"),
                ("m.txt", TreeMode::File, b"m_base\n"),
            ],
            "c0",
            41,
        );
        let side = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[
                ("a.txt", TreeMode::File, b"a_base\n"),
                ("m.txt", TreeMode::File, b"m_base\nm_side\n"),
            ],
            "side branch",
            42,
        );
        let merge_c1 = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![c0, side],
            &[
                ("a.txt", TreeMode::File, b"a_base\na_c0\n"),
                ("m.txt", TreeMode::File, b"m_base\nm_side\n"),
            ],
            "merge side into c0",
            43,
        );
        let draft = mk_kinetic_commit(
            &mut repo,
            &kstore,
            vec![merge_c1],
            &[
                ("a.txt", TreeMode::File, b"a_base\na_c0_fix\n"),
                ("m.txt", TreeMode::File, b"m_base\nm_side_fix\n"),
            ],
            "draft atop merge",
            44,
        );
        let draft_tree = Commit::decode(&repo.get_object(&draft).unwrap().payload)
            .unwrap()
            .tree;
        let plan = plan_absorb(&repo, &kstore, Some(base), &[c0, merge_c1], draft_tree).unwrap();
        assert!(
            !plan
                .absorbed
                .iter()
                .any(|h| h.target_commit_oid == merge_c1.to_hex()),
            "multi-parent merge commit must never receive absorbed hunks: {:?}",
            plan.absorbed
        );
        assert!(
            plan.unattributed.iter().any(|h| h.path == "m.txt"),
            "edit originating in multi-parent merge commit must stay unattributed: {:?}",
            plan.unattributed
        );
        assert!(
            plan.absorbed
                .iter()
                .any(|h| h.path == "a.txt" && h.target_commit_oid == c0.to_hex()),
            "single-parent c0 hunk must still absorb cleanly"
        );

        let out = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0, merge_c1],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
        let new_c0 = out.rewritten.iter().find(|(o, _, _)| *o == c0).unwrap().1;
        let new_merge_c1 = out
            .rewritten
            .iter()
            .find(|(o, _, _)| *o == merge_c1)
            .unwrap()
            .1;
        let new_merge_commit =
            Commit::decode(&repo.get_object(&new_merge_c1).unwrap().payload).unwrap();
        assert_eq!(
            new_merge_commit.parents,
            vec![new_c0, side],
            "restacked merge commit must preserve secondary parent `side`"
        );
        assert_eq!(
            read_commit_file(&repo, new_c0, "a.txt").unwrap().1,
            b"a_base\na_c0_fix\n"
        );
        assert_eq!(
            read_commit_file(&repo, new_merge_c1, "a.txt").unwrap().1,
            b"a_base\na_c0_fix\n"
        );
        assert_eq!(
            read_commit_file(&repo, new_merge_c1, "m.txt").unwrap().1,
            b"m_base\nm_side\n"
        );
        assert_eq!(
            read_commit_file(&repo, out.new_tip_oid, "a.txt").unwrap().1,
            b"a_base\na_c0_fix\n"
        );
        assert_eq!(
            read_commit_file(&repo, out.new_tip_oid, "m.txt").unwrap().1,
            b"m_base\nm_side_fix\n"
        );
    }
}
