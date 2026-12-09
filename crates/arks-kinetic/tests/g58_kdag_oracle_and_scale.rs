//! Gate G58: `K-DAG` incremental vs full vs independent BFS/DFS reference oracle,
//! corrupted index self-healing (`load_or_rebuild`), zero-false-negative changed-path
//! Bloom filter verification across `file <-> dir` and multi-parent merges, and
//! 100,000-commit synthetic DAG scale + integrity verification.
//!
//! Spec: `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` §5.

use arks_hash::ObjectFormat;
use arks_kinetic::{KineticDag, dag_dir};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;
use std::time::Instant;
use tempfile::TempDir;

/// Deterministic xorshift64 PRNG for reproducible DAG and query generation.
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

fn test_sig(ts: i64) -> Signature {
    Signature {
        name: "G58 Tester".into(),
        email: "test@example.invalid".into(),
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

fn put_blob(repo: &mut Repository, bytes: &[u8]) -> Oid {
    repo.store_mut()
        .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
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
    let sig = test_sig(ts);
    let commit = Commit {
        tree,
        parents,
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: format!("{msg}\n"),
    };
    let payload = commit.encode().unwrap();
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload),
        )
        .unwrap()
}

enum TreeNode {
    Leaf(TreeMode, Oid),
    Dir(BTreeMap<String, TreeNode>),
}

fn insert_tree_node(
    dir: &mut BTreeMap<String, TreeNode>,
    parts: &[&str],
    mode: TreeMode,
    oid: Oid,
) {
    assert!(!parts.is_empty(), "empty path component in tree builder");
    if parts.len() == 1 {
        let prev = dir.insert(parts[0].to_string(), TreeNode::Leaf(mode, oid));
        assert!(
            prev.is_none(),
            "duplicate or file/dir collision at {}",
            parts[0]
        );
        return;
    }
    let child = dir
        .entry(parts[0].to_string())
        .or_insert_with(|| TreeNode::Dir(BTreeMap::new()));
    match child {
        TreeNode::Dir(sub) => insert_tree_node(sub, &parts[1..], mode, oid),
        TreeNode::Leaf(_, _) => panic!("path collision under {}", parts[0]),
    }
}

fn write_tree_node(repo: &mut Repository, dir: &BTreeMap<String, TreeNode>) -> Oid {
    let mut entries = Vec::with_capacity(dir.len());
    for (name, node) in dir {
        match node {
            TreeNode::Leaf(mode, oid) => entries.push(TreeEntry {
                mode: *mode,
                name: name.clone(),
                oid: *oid,
            }),
            TreeNode::Dir(sub) => {
                let sub_oid = write_tree_node(repo, sub);
                entries.push(TreeEntry {
                    mode: TreeMode::Tree,
                    name: name.clone(),
                    oid: sub_oid,
                });
            }
        }
    }
    put_tree(repo, entries)
}

/// Build a nested Git tree object from a flat `path -> (TreeMode, bytes)` snapshot.
fn build_nested_tree(repo: &mut Repository, files: &BTreeMap<String, (TreeMode, Vec<u8>)>) -> Oid {
    let mut root: BTreeMap<String, TreeNode> = BTreeMap::new();
    for (path, (mode, bytes)) in files {
        assert!(
            !mode.is_tree(),
            "leaf map must not contain raw tree entries"
        );
        let blob_oid = put_blob(repo, bytes);
        let parts: Vec<&str> = path.split('/').collect();
        insert_tree_node(&mut root, &parts, *mode, blob_oid);
    }
    write_tree_node(repo, &root)
}

/// Independent brute-force BFS/DFS reference oracle over raw commit parent maps.
struct BfsDagOracle {
    all_oids: Vec<String>,
    parents: HashMap<String, Vec<String>>,
    children: HashMap<String, Vec<String>>,
}

impl BfsDagOracle {
    fn from_repo_commits(repo: &Repository, heads: &[Oid]) -> Self {
        let mut raw_parents: HashMap<Oid, Vec<Oid>> = HashMap::new();
        let mut queue: VecDeque<Oid> = VecDeque::new();
        for &h in heads {
            if raw_parents.contains_key(&h) {
                continue;
            }
            if let Ok(raw) = repo.get_object(&h)
                && raw.kind == ObjectKind::Commit
                && let Ok(c) = Commit::decode(&raw.payload)
            {
                raw_parents.insert(h, c.parents);
                queue.push_back(h);
            }
        }
        while let Some(oid) = queue.pop_front() {
            let ps = raw_parents.get(&oid).cloned().unwrap_or_default();
            for p in ps {
                if raw_parents.contains_key(&p) {
                    continue;
                }
                if let Ok(raw) = repo.get_object(&p)
                    && raw.kind == ObjectKind::Commit
                    && let Ok(c) = Commit::decode(&raw.payload)
                {
                    raw_parents.insert(p, c.parents);
                    queue.push_back(p);
                }
            }
        }

        let mut parents: HashMap<String, Vec<String>> = HashMap::new();
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        let mut all_oids: Vec<String> = Vec::with_capacity(raw_parents.len());

        for (&oid, ps) in &raw_parents {
            let hex = oid.to_hex();
            all_oids.push(hex.clone());
            children.entry(hex.clone()).or_default();
            let mut present_ps = Vec::new();
            for p in ps {
                if raw_parents.contains_key(p) {
                    let p_hex = p.to_hex();
                    present_ps.push(p_hex.clone());
                    children.entry(p_hex).or_default().push(hex.clone());
                }
            }
            parents.insert(hex, present_ps);
        }
        all_oids.sort();
        Self {
            all_oids,
            parents,
            children,
        }
    }

    fn bfs_is_ancestor(&self, ancestor: &str, descendant: &str) -> bool {
        if !self.parents.contains_key(ancestor) || !self.parents.contains_key(descendant) {
            return false;
        }
        if ancestor == descendant {
            return true;
        }
        let mut visited: HashSet<&str> = HashSet::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        visited.insert(descendant);
        queue.push_back(descendant);
        while let Some(cur) = queue.pop_front() {
            if let Some(ps) = self.parents.get(cur) {
                for p in ps {
                    if p == ancestor {
                        return true;
                    }
                    if visited.insert(p.as_str()) {
                        queue.push_back(p.as_str());
                    }
                }
            }
        }
        false
    }

    fn bfs_ancestors(&self, seeds: &[String]) -> BTreeSet<String> {
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        for s in seeds {
            if self.parents.contains_key(s) && visited.insert(s.clone()) {
                queue.push_back(s.clone());
            }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(ps) = self.parents.get(&cur) {
                for p in ps {
                    if visited.insert(p.clone()) {
                        queue.push_back(p.clone());
                    }
                }
            }
        }
        visited
    }

    fn bfs_descendants(&self, seeds: &[String]) -> BTreeSet<String> {
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        for s in seeds {
            if self.children.contains_key(s) && visited.insert(s.clone()) {
                queue.push_back(s.clone());
            }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(cs) = self.children.get(&cur) {
                for c in cs {
                    if visited.insert(c.clone()) {
                        queue.push_back(c.clone());
                    }
                }
            }
        }
        visited
    }

    fn bfs_heads(&self, sub: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for u in sub {
            let has_child = self
                .children
                .get(u)
                .is_some_and(|cs| cs.iter().any(|c| sub.contains(c)));
            if !has_child {
                out.insert(u.clone());
            }
        }
        out
    }

    fn bfs_roots(&self, sub: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for u in sub {
            let has_parent = self
                .parents
                .get(u)
                .is_some_and(|ps| ps.iter().any(|p| sub.contains(p)));
            if !has_parent {
                out.insert(u.clone());
            }
        }
        out
    }
}

fn assert_dag_matches_oracle(
    label: &str,
    dag_inc: &KineticDag,
    dag_full: &KineticDag,
    oracle: &BfsDagOracle,
    rng: &mut XorShift64,
) {
    assert!(
        dag_inc.verify_integrity().is_ok(),
        "{label}: incremental DAG failed verify_integrity: {:?}",
        dag_inc.verify_integrity()
    );
    assert!(
        dag_full.verify_integrity().is_ok(),
        "{label}: full DAG failed verify_integrity: {:?}",
        dag_full.verify_integrity()
    );

    let full_set: BTreeSet<String> = dag_full.all_oids().into_iter().collect();
    let inc_set: BTreeSet<String> = dag_inc.all_oids().into_iter().collect();
    let oracle_set: BTreeSet<String> = oracle.all_oids.iter().cloned().collect();
    assert_eq!(inc_set, full_set, "{label}: incremental vs full OID sets");
    assert_eq!(full_set, oracle_set, "{label}: full vs BFS oracle OID sets");

    // Exhaustive all-pairs ancestry verification: O(N^2) with N <= 40 (< 1,600 pairs per repo).
    for u in &oracle.all_oids {
        for v in &oracle.all_oids {
            let exp = oracle.bfs_is_ancestor(u, v);
            let got_full = dag_full.is_ancestor(u, v);
            let got_inc = dag_inc.is_ancestor(u, v);
            assert_eq!(
                got_full, exp,
                "{label}: full is_ancestor({u}, {v}) mismatch"
            );
            assert_eq!(
                got_inc, exp,
                "{label}: incremental is_ancestor({u}, {v}) mismatch"
            );
        }
    }

    // Absent OID queries must always return false.
    let missing = "0000000000000000000000000000000000000000";
    assert!(!dag_full.is_ancestor(missing, missing));
    assert!(!dag_inc.is_ancestor(missing, missing));
    if let Some(first) = oracle.all_oids.first() {
        assert!(!dag_full.is_ancestor(missing, first));
        assert!(!dag_full.is_ancestor(first, missing));
        assert!(!dag_inc.is_ancestor(missing, first));
        assert!(!dag_inc.is_ancestor(first, missing));
    }

    // Multi-seed set queries: ancestors_of, descendants_of, heads_of, roots_of.
    let n = oracle.all_oids.len();
    let mut seed_sets: Vec<Vec<String>> = vec![vec![]];
    if n > 0 {
        seed_sets.push(vec![oracle.all_oids[0].clone()]);
        seed_sets.push(vec![oracle.all_oids[n - 1].clone()]);
        seed_sets.push(vec![
            oracle.all_oids[0].clone(),
            oracle.all_oids[n / 2].clone(),
            oracle.all_oids[n - 1].clone(),
        ]);
        seed_sets.push(oracle.all_oids.clone());
        for _ in 0..8 {
            let count = 1 + rng.next_usize(n.min(6));
            let mut s = Vec::with_capacity(count);
            for _ in 0..count {
                s.push(oracle.all_oids[rng.next_usize(n)].clone());
            }
            seed_sets.push(s);
        }
    }

    for seeds in &seed_sets {
        let exp_anc = oracle.bfs_ancestors(seeds);
        assert_eq!(
            dag_full.ancestors_of(seeds),
            exp_anc,
            "{label}: full ancestors_of mismatch"
        );
        assert_eq!(
            dag_inc.ancestors_of(seeds),
            exp_anc,
            "{label}: inc ancestors_of mismatch"
        );

        let exp_desc = oracle.bfs_descendants(seeds);
        assert_eq!(
            dag_full.descendants_of(seeds),
            exp_desc,
            "{label}: full descendants_of mismatch"
        );
        assert_eq!(
            dag_inc.descendants_of(seeds),
            exp_desc,
            "{label}: inc descendants_of mismatch"
        );

        let sub: BTreeSet<String> = seeds.iter().cloned().collect();
        let exp_heads = oracle.bfs_heads(&sub);
        let full_heads: BTreeSet<String> = dag_full.heads_of(&sub).into_iter().collect();
        let inc_heads: BTreeSet<String> = dag_inc.heads_of(&sub).into_iter().collect();
        assert_eq!(full_heads, exp_heads, "{label}: full heads_of mismatch");
        assert_eq!(inc_heads, exp_heads, "{label}: inc heads_of mismatch");
        assert_eq!(
            dag_inc.heads_of(&sub),
            dag_full.heads_of(&sub),
            "{label}: inc vs full heads_of ordering mismatch"
        );

        let exp_roots = oracle.bfs_roots(&sub);
        let full_roots: BTreeSet<String> = dag_full.roots_of(&sub).into_iter().collect();
        let inc_roots: BTreeSet<String> = dag_inc.roots_of(&sub).into_iter().collect();
        assert_eq!(full_roots, exp_roots, "{label}: full roots_of mismatch");
        assert_eq!(inc_roots, exp_roots, "{label}: inc roots_of mismatch");
        assert_eq!(
            dag_inc.roots_of(&sub),
            dag_full.roots_of(&sub),
            "{label}: inc vs full roots_of ordering mismatch"
        );
    }
}

fn mk_simple_commit(repo: &mut Repository, parents: Vec<Oid>, tag: &str, ts: i64) -> Oid {
    let b = put_blob(repo, format!("payload-{tag}-{ts}\n").as_bytes());
    let t = put_tree(
        repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: format!("file_{ts}.txt"),
            oid: b,
        }],
    );
    put_commit(repo, t, parents, tag, ts)
}

fn verify_repo_case(
    label: &str,
    repo: &Repository,
    all_heads: &[Oid],
    waves: &[Vec<Oid>],
    start_empty: bool,
    rng: &mut XorShift64,
) {
    let oracle = BfsDagOracle::from_repo_commits(repo, all_heads);
    let dag_full = KineticDag::build_from_repo(repo, all_heads).unwrap();

    let mut dag_inc = if start_empty {
        KineticDag::build_from_repo(repo, &[]).unwrap()
    } else {
        KineticDag::build_from_repo(repo, &waves[0]).unwrap()
    };
    assert!(dag_inc.verify_integrity().is_ok());

    let start_idx = if start_empty { 0 } else { 1 };
    for wave in &waves[start_idx..] {
        let before = dag_inc.len();
        let added = dag_inc.update_incremental(repo, wave, true).unwrap();
        assert_eq!(
            dag_inc.len() - before,
            added,
            "{label}: update_incremental returned wrong added count"
        );
        assert!(
            dag_inc.verify_integrity().is_ok(),
            "{label}: intermediate incremental wave failed verify_integrity"
        );
    }

    // Re-applying all heads must be a zero-delta idempotent no-op.
    let noop_added = dag_inc.update_incremental(repo, all_heads, true).unwrap();
    assert_eq!(noop_added, 0, "{label}: idempotent re-update must add 0");

    assert_dag_matches_oracle(label, &dag_inc, &dag_full, &oracle, rng);
}

fn verify_corrupt_index_self_healing(repo: &Repository, all_heads: &[Oid], rng: &mut XorShift64) {
    let oracle = BfsDagOracle::from_repo_commits(repo, all_heads);
    let dag_full = KineticDag::build_from_repo(repo, all_heads).unwrap();
    let common_dir = repo.common_dir();
    let index_path = dag_dir(common_dir).join("index.bin");
    let legacy_json_path = dag_dir(common_dir).join("index.json");

    // 1. Missing index -> rebuild cleanly.
    for p in [&index_path, &legacy_json_path] {
        if p.exists() {
            fs::remove_file(p).unwrap();
        }
    }
    let from_missing = KineticDag::load_or_rebuild(common_dir, repo, all_heads).unwrap();
    assert_dag_matches_oracle("heal-missing", &from_missing, &dag_full, &oracle, rng);

    // 2. Valid saved binary index -> load cleanly.
    dag_full.save(common_dir).unwrap();
    assert!(index_path.is_file());
    let from_valid = KineticDag::load_or_rebuild(common_dir, repo, all_heads).unwrap();
    assert_dag_matches_oracle("heal-valid", &from_valid, &dag_full, &oracle, rng);

    // 3. Truncated binary corruption -> auto-heal via full rebuild.
    let raw_bytes = fs::read(&index_path).unwrap();
    fs::write(&index_path, &raw_bytes[..raw_bytes.len() / 2]).unwrap();
    let from_trunc = KineticDag::load_or_rebuild(common_dir, repo, all_heads).unwrap();
    assert_dag_matches_oracle("heal-truncated-bin", &from_trunc, &dag_full, &oracle, rng);

    // 4. Garbage binary corruption -> auto-heal.
    fs::write(&index_path, b"\x00\xff\xfe not valid kdag bin").unwrap();
    let from_garbage = KineticDag::load_or_rebuild(common_dir, repo, all_heads).unwrap();
    assert_dag_matches_oracle("heal-garbage", &from_garbage, &dag_full, &oracle, rng);

    // 5. Tampered topological generation (violates gen(parent) < gen(child) and gen >= 1).
    let mut bad_gen = dag_full.clone();
    let child_idx = bad_gen
        .nodes
        .iter()
        .position(|n| !n.parents.is_empty())
        .expect("corrupt-healing fixture must contain a non-root commit");
    let parent_idx = bad_gen.nodes[child_idx].parents[0] as usize;
    bad_gen.nodes[child_idx].generation = bad_gen.nodes[parent_idx].generation;
    assert!(
        bad_gen.verify_integrity().is_err(),
        "verify_integrity must reject child.generation <= parent.generation"
    );
    fs::write(&index_path, bad_gen.to_binary().unwrap()).unwrap();
    let from_bad_gen = KineticDag::load_or_rebuild(common_dir, repo, all_heads).unwrap();
    assert_dag_matches_oracle("heal-tampered-gen", &from_bad_gen, &dag_full, &oracle, rng);

    // 6. Tampered Euler interval (entry > exit) — rejected in-memory and healed on load_or_rebuild.
    let mut bad_interval = dag_full.clone();
    bad_interval.nodes[0].entry = 999_999;
    bad_interval.nodes[0].exit = 1;
    assert!(
        bad_interval.verify_integrity().is_err(),
        "verify_integrity must reject inverted Euler interval entry > exit"
    );
    fs::write(&index_path, bad_interval.to_binary().unwrap()).unwrap();
    let from_bad_interval = KineticDag::load_or_rebuild(common_dir, repo, all_heads).unwrap();
    assert_dag_matches_oracle(
        "heal-tampered-interval",
        &from_bad_interval,
        &dag_full,
        &oracle,
        rng,
    );

    // 7. Tampered out-of-bounds parent index -> rejected by verify_integrity and to_binary,
    //    and healed on disk when present in a legacy index.json or corrupt binary file.
    let mut bad_parent = dag_full.clone();
    bad_parent.nodes[0].parents.push(999_999);
    assert!(
        bad_parent.verify_integrity().is_err(),
        "verify_integrity must reject out-of-bounds parent index"
    );
    assert!(
        bad_parent.to_binary().is_err(),
        "to_binary must reject out-of-bounds parent index"
    );
    let _ = fs::remove_file(&index_path);
    fs::write(&legacy_json_path, serde_json::to_vec(&bad_parent).unwrap()).unwrap();
    let from_bad_parent = KineticDag::load_or_rebuild(common_dir, repo, all_heads).unwrap();
    assert_dag_matches_oracle(
        "heal-tampered-parent",
        &from_bad_parent,
        &dag_full,
        &oracle,
        rng,
    );

    // 8. Legacy index.json fallback when index.bin is absent.
    let _ = fs::remove_file(&index_path);
    fs::write(&legacy_json_path, serde_json::to_vec(&dag_full).unwrap()).unwrap();
    let from_legacy = KineticDag::load_or_rebuild(common_dir, repo, all_heads).unwrap();
    assert_dag_matches_oracle("heal-legacy-json", &from_legacy, &dag_full, &oracle, rng);
}

#[test]
fn g58_kdag_incremental_vs_full_vs_bfs_oracle_complex_dags() {
    let mut rng = XorShift64::new(0x658a_1001_cafe_babe);

    // Repo 1: 3-parent and 4-parent octopus merges with chained follow-ups.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let r0 = mk_simple_commit(&mut repo, vec![], "oct-root", 100);
        let b1 = mk_simple_commit(&mut repo, vec![r0], "oct-b1", 101);
        let b2 = mk_simple_commit(&mut repo, vec![r0], "oct-b2", 102);
        let b3 = mk_simple_commit(&mut repo, vec![r0], "oct-b3", 103);
        let b4 = mk_simple_commit(&mut repo, vec![r0], "oct-b4", 104);
        let b2_tip = mk_simple_commit(&mut repo, vec![b2], "oct-b2-tip", 105);
        let oct3 = mk_simple_commit(&mut repo, vec![b1, b2_tip, b3], "oct-3parent", 106);
        let b4_tip = mk_simple_commit(&mut repo, vec![b4], "oct-b4-tip", 107);
        let side5 = mk_simple_commit(&mut repo, vec![b3], "oct-side5", 108);
        let oct4 = mk_simple_commit(&mut repo, vec![oct3, b4_tip, side5, b1], "oct-4parent", 109);
        let final_tip = mk_simple_commit(&mut repo, vec![oct4], "oct-final", 110);

        let all_heads = vec![final_tip, b2_tip, b4_tip];
        let waves = vec![
            vec![b1],
            vec![b2_tip, b3],
            vec![oct3],
            vec![b4_tip, side5],
            vec![oct4, final_tip],
        ];
        verify_repo_case(
            "octopus-3-and-4",
            &repo,
            &all_heads,
            &waves,
            false,
            &mut rng,
        );
        verify_corrupt_index_self_healing(&repo, &all_heads, &mut rng);
    }

    // Repo 2: Classic and stacked criss-cross diamonds (multiple LCAs).
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let base = mk_simple_commit(&mut repo, vec![], "cc-base", 200);
        let a1 = mk_simple_commit(&mut repo, vec![base], "cc-a1", 201);
        let b1 = mk_simple_commit(&mut repo, vec![base], "cc-b1", 202);
        let m1a = mk_simple_commit(&mut repo, vec![a1, b1], "cc-m1a", 203);
        let m1b = mk_simple_commit(&mut repo, vec![b1, a1], "cc-m1b", 204);
        let m2a = mk_simple_commit(&mut repo, vec![m1a, m1b], "cc-m2a", 205);
        let m2b = mk_simple_commit(&mut repo, vec![m1b, m1a], "cc-m2b", 206);
        let c_side = mk_simple_commit(&mut repo, vec![a1], "cc-side", 207);
        let top = mk_simple_commit(&mut repo, vec![m2a, m2b, c_side], "cc-top", 208);

        let all_heads = vec![top, m2b];
        let waves = vec![
            vec![a1],
            vec![m1a],
            vec![m1b, c_side],
            vec![m2a, m2b],
            vec![top],
        ];
        verify_repo_case(
            "criss-cross-stacked",
            &repo,
            &all_heads,
            &waves,
            true,
            &mut rng,
        );
    }

    // Repo 3: Multi-root completely disconnected histories (4 independent roots).
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let mut tips = Vec::new();
        for root_idx in 0..4usize {
            let mut prev = mk_simple_commit(
                &mut repo,
                vec![],
                &format!("mr-root-{root_idx}"),
                300 + (root_idx * 20) as i64,
            );
            let branch_base = prev;
            for step in 1..=4usize {
                prev = mk_simple_commit(
                    &mut repo,
                    vec![prev],
                    &format!("mr-{root_idx}-s{step}"),
                    300 + (root_idx * 20 + step) as i64,
                );
            }
            let side = mk_simple_commit(
                &mut repo,
                vec![branch_base],
                &format!("mr-{root_idx}-side"),
                310 + (root_idx * 20) as i64,
            );
            let merged = mk_simple_commit(
                &mut repo,
                vec![prev, side],
                &format!("mr-{root_idx}-join"),
                315 + (root_idx * 20) as i64,
            );
            tips.push(merged);
        }
        let waves = vec![vec![tips[0]], vec![tips[1]], vec![tips[2], tips[3]]];
        verify_repo_case("multi-root-disjoint", &repo, &tips, &waves, false, &mut rng);
    }

    // Repo 4: Multi-root histories partially joined via 2-parent and 3-parent merges.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let r0 = mk_simple_commit(&mut repo, vec![], "j-r0", 400);
        let r1 = mk_simple_commit(&mut repo, vec![], "j-r1", 401);
        let r2 = mk_simple_commit(&mut repo, vec![], "j-r2", 402);
        let r3 = mk_simple_commit(&mut repo, vec![], "j-r3", 403);
        let c0 = mk_simple_commit(&mut repo, vec![r0], "j-c0", 404);
        let c1 = mk_simple_commit(&mut repo, vec![r1], "j-c1", 405);
        let c2 = mk_simple_commit(&mut repo, vec![r2], "j-c2", 406);
        let m01 = mk_simple_commit(&mut repo, vec![c0, c1], "j-m01", 407);
        let m012 = mk_simple_commit(&mut repo, vec![m01, c2, r0], "j-m012", 408);
        let c3 = mk_simple_commit(&mut repo, vec![r3], "j-c3", 409);

        let all_heads = vec![m012, c3, c1];
        let waves = vec![vec![c0], vec![c1, c3], vec![m01], vec![m012]];
        verify_repo_case(
            "multi-root-partially-joined",
            &repo,
            &all_heads,
            &waves,
            true,
            &mut rng,
        );
    }

    // Repo 5: Shallow boundaries (commits pointing to absent parent OIDs).
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let ghost_a = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
        let ghost_b = Oid::from_hex("2222222222222222222222222222222222222222").unwrap();
        let ghost_c = Oid::from_hex("3333333333333333333333333333333333333333").unwrap();

        let s1 = mk_simple_commit(&mut repo, vec![ghost_a], "shallow-1", 500);
        let s2 = mk_simple_commit(&mut repo, vec![s1], "shallow-2", 501);
        let s_merge_mixed =
            mk_simple_commit(&mut repo, vec![s2, ghost_b], "shallow-merge-mixed", 502);
        let s_merge_ghost_first =
            mk_simple_commit(&mut repo, vec![ghost_c, s1], "shallow-ghost-first", 503);
        let s_all_ghosts =
            mk_simple_commit(&mut repo, vec![ghost_a, ghost_b], "shallow-all-ghosts", 504);
        let s_top = mk_simple_commit(
            &mut repo,
            vec![s_merge_mixed, s_merge_ghost_first, s_all_ghosts],
            "shallow-top",
            505,
        );

        let all_heads = vec![s_top, s_all_ghosts];
        let waves = vec![
            vec![s1],
            vec![s_merge_mixed],
            vec![s_merge_ghost_first, s_all_ghosts],
            vec![s_top],
        ];
        verify_repo_case(
            "shallow-boundaries",
            &repo,
            &all_heads,
            &waves,
            false,
            &mut rng,
        );
        verify_corrupt_index_self_healing(&repo, &all_heads, &mut rng);
    }

    // Repos 6..=13 (8 distinct seeded dense random DAGs with 25-40 commits each).
    for case_idx in 0..8usize {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let commit_count = 25 + (case_idx * 2); // 25..=39 commits
        let mut commits: Vec<Oid> = Vec::with_capacity(commit_count);
        let ghost = Oid::from_hex(&format!("{:040x}", 0xdead_0000u64 + case_idx as u64)).unwrap();

        for i in 0..commit_count {
            let mut parents: Vec<Oid> = Vec::new();
            if i == 0 || (i % 11 == 0 && rng.next_usize(3) == 0) {
                // Additional root commit or shallow boundary commit.
                if case_idx % 3 == 0 && i > 0 {
                    parents.push(ghost);
                }
            } else {
                let desired_parents = match rng.next_usize(10) {
                    0..=4 => 1,
                    5..=7 => 2,
                    8 => 3,
                    _ => 4,
                };
                let max_parents = desired_parents.min(commits.len());
                let mut chosen: HashSet<usize> = HashSet::new();
                while chosen.len() < max_parents {
                    // Bias slightly toward recent commits while allowing deep back-edges.
                    let pick = if rng.next_usize(3) == 0 {
                        rng.next_usize(commits.len())
                    } else {
                        let window = commits.len().min(8);
                        commits.len() - 1 - rng.next_usize(window)
                    };
                    if chosen.insert(pick) {
                        parents.push(commits[pick]);
                    }
                }
            }
            let c = mk_simple_commit(
                &mut repo,
                parents,
                &format!("rand-{case_idx}-c{i}"),
                1_000 + (case_idx * 100 + i) as i64,
            );
            commits.push(c);
        }

        // Split all commits (or all tips + intermediate commits) into incremental waves of 1..=5 heads.
        let mut waves: Vec<Vec<Oid>> = Vec::new();
        let mut idx = 0usize;
        while idx < commits.len() {
            let chunk = 1 + rng.next_usize(5);
            let end = (idx + chunk).min(commits.len());
            waves.push(commits[idx..end].to_vec());
            idx = end;
        }
        // Pass every commit as a head candidate so even unmerged side tips are covered.
        verify_repo_case(
            &format!("random-dense-dag-{case_idx}"),
            &repo,
            &commits,
            &waves,
            case_idx % 2 == 0,
            &mut rng,
        );
    }
}

/// Independent ground-truth recursive tree flattener for Bloom zero-FN oracle.
fn flatten_tree_oracle(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Option<Oid>,
) -> BTreeMap<String, (TreeMode, Oid)> {
    fn walk(
        repo: &Repository,
        oid_kind: OidKind,
        prefix: &str,
        tree_oid: Oid,
        out: &mut BTreeMap<String, (TreeMode, Oid)>,
    ) {
        let raw = repo.get_object(&tree_oid).expect("tree object must exist");
        assert_eq!(raw.kind, ObjectKind::Tree);
        let tree = Tree::decode(&raw.payload, oid_kind).expect("tree must decode");
        for entry in tree.entries {
            let full = if prefix.is_empty() {
                entry.name
            } else {
                format!("{prefix}/{}", entry.name)
            };
            if entry.mode.is_tree() {
                walk(repo, oid_kind, &full, entry.oid, out);
            } else {
                out.insert(full, (entry.mode, entry.oid));
            }
        }
    }

    let mut out = BTreeMap::new();
    if let Some(oid) = tree_oid {
        walk(repo, oid_kind, "", oid, &mut out);
    }
    out
}

fn ground_truth_changed_paths(
    repo: &Repository,
    oid_kind: OidKind,
    parent_tree: Option<Oid>,
    commit_tree: Oid,
) -> BTreeSet<String> {
    let map_a = flatten_tree_oracle(repo, oid_kind, parent_tree);
    let map_b = flatten_tree_oracle(repo, oid_kind, Some(commit_tree));
    let mut changed = BTreeSet::new();
    for (k, v) in &map_a {
        if map_b.get(k) != Some(v) {
            changed.insert(k.clone());
        }
    }
    for (k, v) in &map_b {
        if map_a.get(k) != Some(v) {
            changed.insert(k.clone());
        }
    }
    changed
}

fn assert_zero_false_negatives(label: &str, repo: &Repository, dag: &KineticDag, commits: &[Oid]) {
    let oid_kind = OidKind::Sha1;
    let mut total_checked_paths = 0usize;
    let mut total_checked_prefixes = 0usize;

    for &oid in commits {
        let hex = oid.to_hex();
        let node = dag
            .node(&hex)
            .unwrap_or_else(|| panic!("{label}: commit {hex} missing from KineticDag"));
        let raw = repo.get_object(&oid).unwrap();
        let commit = Commit::decode(&raw.payload).unwrap();
        let first_parent_tree = commit.parents.first().and_then(|p| {
            repo.get_object(p)
                .ok()
                .and_then(|r| Commit::decode(&r.payload).ok())
                .map(|pc| pc.tree)
        });
        let changed = ground_truth_changed_paths(repo, oid_kind, first_parent_tree, commit.tree);
        for path in &changed {
            total_checked_paths += 1;
            assert!(
                node.changed_paths.may_contain(path),
                "{label}: FALSE NEGATIVE on commit {hex} for changed path `{path}`"
            );
            let mut cur = path.as_str();
            while let Some(slash) = cur.rfind('/') {
                cur = &cur[..slash];
                if !cur.is_empty() {
                    total_checked_prefixes += 1;
                    assert!(
                        node.changed_paths.may_contain(cur),
                        "{label}: FALSE NEGATIVE on commit {hex} for parent prefix `{cur}` of `{path}`"
                    );
                }
            }
        }
    }

    assert!(
        total_checked_paths >= 80,
        "expected >=80 ground-truth changed file assertions, got {total_checked_paths}"
    );
    assert!(
        total_checked_prefixes >= 80,
        "expected >=80 ground-truth directory prefix assertions, got {total_checked_prefixes}"
    );
}

#[test]
fn g58_changed_paths_bloom_zero_false_negatives_oracle() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let mut commits: Vec<Oid> = Vec::new();
    let mut ts = 2_000i64;

    let mut state: BTreeMap<String, (TreeMode, Vec<u8>)> = BTreeMap::new();
    let mut record = |repo: &mut Repository,
                      state: &BTreeMap<String, (TreeMode, Vec<u8>)>,
                      parents: Vec<Oid>,
                      msg: &str|
     -> Oid {
        ts += 1;
        let tree = build_nested_tree(repo, state);
        let c = put_commit(repo, tree, parents, msg, ts);
        commits.push(c);
        c
    };

    // Commit 0: root with nested directories, regular files, executable, and a file to be morph-replaced.
    state.insert(
        "README.md".into(),
        (TreeMode::File, b"root readme\n".to_vec()),
    );
    state.insert(
        "src/lib.rs".into(),
        (TreeMode::File, b"pub fn root() {}\n".to_vec()),
    );
    state.insert(
        "src/core/engine/state.rs".into(),
        (TreeMode::File, b"pub struct State;\n".to_vec()),
    );
    state.insert(
        "scripts/build.sh".into(),
        (TreeMode::File, b"#!/bin/sh\necho build\n".to_vec()),
    );
    state.insert(
        "morph_top".into(),
        (TreeMode::File, b"i am a file\n".to_vec()),
    );
    state.insert(
        "pkg/morph_nested".into(),
        (TreeMode::File, b"nested file\n".to_vec()),
    );
    let mut head = record(&mut repo, &state, vec![], "c0: root");

    // Commits 1..=12: nested file adds across deep directories.
    for i in 0..12usize {
        let p = format!("crates/mod_{:02}/src/sub_{}/file_{i}.rs", i % 4, i % 3);
        state.insert(
            p,
            (
                TreeMode::File,
                format!("pub const V: usize = {i};\n").into_bytes(),
            ),
        );
        head = record(&mut repo, &state, vec![head], &format!("add-{i}"));
    }

    // Commits 13..=20: in-place file modifications.
    let mut single_file_commits: Vec<Oid> = Vec::new();
    for i in 0..8usize {
        let p = format!("crates/mod_{:02}/src/sub_{}/file_{i}.rs", i % 4, i % 3);
        state.insert(
            p,
            (
                TreeMode::File,
                format!("pub const V: usize = {};\n", i + 100).into_bytes(),
            ),
        );
        head = record(&mut repo, &state, vec![head], &format!("mod-{i}"));
        single_file_commits.push(head);
    }

    // Commits 21..=26: renames (same directory and cross-directory).
    for i in 0..6usize {
        let old_p = format!("crates/mod_{:02}/src/sub_{}/file_{i}.rs", i % 4, i % 3);
        let (_, bytes) = state.remove(&old_p).unwrap();
        let new_p = format!("renamed/tier_{}/moved_{i}.rs", i % 2);
        state.insert(new_p, (TreeMode::File, bytes));
        head = record(&mut repo, &state, vec![head], &format!("rename-{i}"));
    }

    // Commits 27..=30: executable mode flips (with identical blob bytes AND modified bytes) + symlinks.
    let (_, sh_bytes) = state.get("scripts/build.sh").unwrap().clone();
    state.insert(
        "scripts/build.sh".into(),
        (TreeMode::Executable, sh_bytes.clone()),
    );
    head = record(&mut repo, &state, vec![head], "chmod +x same bytes");

    state.insert("scripts/build.sh".into(), (TreeMode::File, sh_bytes));
    head = record(&mut repo, &state, vec![head], "chmod -x same bytes");

    state.insert(
        "scripts/deploy.sh".into(),
        (TreeMode::Executable, b"#!/bin/sh\necho deploy\n".to_vec()),
    );
    head = record(&mut repo, &state, vec![head], "add executable script");

    state.insert(
        "links/current".into(),
        (TreeMode::Symlink, b"../README.md".to_vec()),
    );
    head = record(&mut repo, &state, vec![head], "add symlink");

    // Commits 31..=36: file -> dir and dir -> file replacements (both top-level and nested).
    state.remove("morph_top").unwrap();
    state.insert(
        "morph_top/a.rs".into(),
        (TreeMode::File, b"pub fn a() {}\n".to_vec()),
    );
    state.insert(
        "morph_top/deep/nested/b.rs".into(),
        (TreeMode::File, b"pub fn b() {}\n".to_vec()),
    );
    head = record(&mut repo, &state, vec![head], "top-level file -> dir");

    state.remove("pkg/morph_nested").unwrap();
    state.insert(
        "pkg/morph_nested/sub/leaf.txt".into(),
        (TreeMode::File, b"nested leaf\n".to_vec()),
    );
    state.insert(
        "pkg/morph_nested/other.txt".into(),
        (TreeMode::File, b"other leaf\n".to_vec()),
    );
    head = record(&mut repo, &state, vec![head], "nested file -> dir");

    // Modify inside newly created dir.
    state.insert(
        "morph_top/deep/nested/b.rs".into(),
        (TreeMode::File, b"pub fn b_v2() {}\n".to_vec()),
    );
    head = record(&mut repo, &state, vec![head], "modify inside morphed dir");

    // Collapse top-level dir back to a file (`dir -> file`).
    state.remove("morph_top/a.rs").unwrap();
    state.remove("morph_top/deep/nested/b.rs").unwrap();
    state.insert(
        "morph_top".into(),
        (TreeMode::File, b"back to a regular file\n".to_vec()),
    );
    head = record(&mut repo, &state, vec![head], "top-level dir -> file");

    // Collapse nested dir back to an executable file (`dir -> file`).
    state.remove("pkg/morph_nested/sub/leaf.txt").unwrap();
    state.remove("pkg/morph_nested/other.txt").unwrap();
    state.insert(
        "pkg/morph_nested".into(),
        (
            TreeMode::Executable,
            b"#!/bin/sh\necho collapsed\n".to_vec(),
        ),
    );
    head = record(
        &mut repo,
        &state,
        vec![head],
        "nested dir -> executable file",
    );

    // Empty commit (identical tree as parent).
    head = record(&mut repo, &state, vec![head], "empty commit");

    // Commits 37..=42: file deletions (including emptying entire nested directories).
    for del in [
        "renamed/tier_0/moved_0.rs",
        "renamed/tier_1/moved_1.rs",
        "renamed/tier_0/moved_2.rs",
        "links/current",
        "crates/mod_02/src/sub_0/file_6.rs",
        "crates/mod_03/src/sub_1/file_7.rs",
    ] {
        state.remove(del).unwrap();
        head = record(&mut repo, &state, vec![head], &format!("delete {del}"));
    }

    // Build divergent side branches off `head` for 2-parent and 3-parent merges (commits 43..=56).
    let fork_base = head;
    let base_state = state.clone();

    // Branch A: file -> dir + nested additions.
    let mut state_a = base_state.clone();
    state_a.insert(
        "branch_a/sub/one.rs".into(),
        (TreeMode::File, b"branch a1\n".to_vec()),
    );
    let ba1 = record(&mut repo, &state_a, vec![fork_base], "branch-a-1");
    state_a.remove("morph_top").unwrap();
    state_a.insert(
        "morph_top/from_a/file.rs".into(),
        (TreeMode::File, b"a morphed dir\n".to_vec()),
    );
    let ba2 = record(&mut repo, &state_a, vec![ba1], "branch-a-2 file->dir");

    // Branch B: nested additions + mode flip + deletion.
    let mut state_b = base_state.clone();
    state_b.insert(
        "branch_b/deep/two.rs".into(),
        (TreeMode::File, b"branch b1\n".to_vec()),
    );
    let bb1 = record(&mut repo, &state_b, vec![fork_base], "branch-b-1");
    state_b.insert(
        "scripts/deploy.sh".into(),
        (TreeMode::File, b"#!/bin/sh\necho deploy\n".to_vec()),
    );
    state_b.remove("README.md").unwrap();
    let bb2 = record(&mut repo, &state_b, vec![bb1], "branch-b-2 chmod+del");

    // Branch C: nested additions + dir -> file transition on `src/core`.
    let mut state_c = base_state.clone();
    state_c.insert(
        "branch_c/x/y/z.rs".into(),
        (TreeMode::File, b"branch c1\n".to_vec()),
    );
    let bc1 = record(&mut repo, &state_c, vec![fork_base], "branch-c-1");
    state_c.remove("src/core/engine/state.rs").unwrap();
    state_c.insert(
        "src/core".into(),
        (TreeMode::File, b"collapsed core dir\n".to_vec()),
    );
    let bc2 = record(&mut repo, &state_c, vec![bc1], "branch-c-2 dir->file");

    // 2-parent merge 1 (ba2 + bb2 + conflict resolution edit).
    let mut state_m2_1 = state_a.clone();
    state_m2_1.insert(
        "branch_b/deep/two.rs".into(),
        (TreeMode::File, b"branch b1\n".to_vec()),
    );
    state_m2_1.insert(
        "scripts/deploy.sh".into(),
        (TreeMode::File, b"#!/bin/sh\necho deploy\n".to_vec()),
    );
    state_m2_1.remove("README.md");
    state_m2_1.insert(
        "merges/m2_resolution.txt".into(),
        (TreeMode::File, b"resolved m2_1\n".to_vec()),
    );
    let m2_1 = record(&mut repo, &state_m2_1, vec![ba2, bb2], "merge-2p-1");

    // 2-parent merge 2 (opposite parent order: bb2 first, ba2 second!).
    let mut state_m2_2 = state_m2_1.clone();
    state_m2_2.insert(
        "merges/m2_alt.txt".into(),
        (TreeMode::File, b"resolved m2_2\n".to_vec()),
    );
    let m2_2 = record(&mut repo, &state_m2_2, vec![bb2, ba2], "merge-2p-2-swapped");

    // 3-parent octopus merge 1 (ba2 + bb2 + bc2).
    let mut state_oct1 = state_m2_1.clone();
    state_oct1.insert(
        "branch_c/x/y/z.rs".into(),
        (TreeMode::File, b"branch c1\n".to_vec()),
    );
    state_oct1.remove("src/core/engine/state.rs");
    state_oct1.insert(
        "src/core".into(),
        (TreeMode::File, b"collapsed core dir\n".to_vec()),
    );
    state_oct1.insert(
        "merges/oct1.txt".into(),
        (TreeMode::File, b"octopus 1\n".to_vec()),
    );
    let oct1 = record(
        &mut repo,
        &state_oct1,
        vec![ba2, bb2, bc2],
        "merge-3p-octopus-1",
    );

    // 3-parent octopus merge 2 (m2_1 + m2_2 + bc2 with another dir -> file).
    let mut state_oct2 = state_oct1.clone();
    state_oct2.remove("morph_top/from_a/file.rs");
    state_oct2.insert(
        "morph_top".into(),
        (TreeMode::File, b"octopus collapsed morph_top\n".to_vec()),
    );
    state_oct2.insert(
        "merges/oct2_final.rs".into(),
        (TreeMode::File, b"pub fn oct2() {}\n".to_vec()),
    );
    let oct2 = record(
        &mut repo,
        &state_oct2,
        vec![m2_1, m2_2, bc2],
        "merge-3p-octopus-2",
    );

    // Follow-up commits after octopus merge so total exceeds 55 commits.
    let mut tail_state = state_oct2;
    let mut tail = oct2;
    for k in 0..4usize {
        tail_state.insert(
            format!("post_oct/layer_{k}/item.rs"),
            (TreeMode::File, format!("// post {k}\n").into_bytes()),
        );
        tail = record(&mut repo, &tail_state, vec![tail], &format!("post-oct-{k}"));
    }

    assert!(
        commits.len() >= 55,
        "expected >=55 commits in Bloom oracle repo, got {}",
        commits.len()
    );

    let all_heads = vec![tail, oct1, m2_2];
    let dag_full = KineticDag::build_from_repo(&repo, &all_heads).unwrap();
    assert!(dag_full.verify_integrity().is_ok());
    assert_eq!(dag_full.len(), commits.len());
    assert_zero_false_negatives("bloom-full", &repo, &dag_full, &commits);

    // Also verify incremental Bloom construction has zero false negatives!
    let mut dag_inc = KineticDag::build_from_repo(&repo, &[fork_base]).unwrap();
    dag_inc
        .update_incremental(&repo, &[ba2, bb2, bc2], true)
        .unwrap();
    dag_inc
        .update_incremental(&repo, &[m2_1, m2_2, oct1], true)
        .unwrap();
    dag_inc.update_incremental(&repo, &[tail], true).unwrap();
    assert!(dag_inc.verify_integrity().is_ok());
    assert_eq!(dag_inc.len(), commits.len());
    assert_zero_false_negatives("bloom-incremental", &repo, &dag_inc, &commits);

    // Anti-tautology sanity check: single-file commits must prune unrelated paths.
    let unrelated = "definitely/untouched/sentinel_path_98765.rs";
    let pruned_count = single_file_commits
        .iter()
        .filter(|oid| {
            !dag_full
                .node(&oid.to_hex())
                .unwrap()
                .changed_paths
                .may_contain(unrelated)
        })
        .count();
    assert!(
        pruned_count >= 6,
        "Bloom filter should prune unrelated path on single-file commits, pruned={pruned_count}"
    );
}

#[derive(Clone, Copy)]
enum SyntheticNode {
    TrunkA(usize),
    TrunkB(usize),
    OrphanC(usize),
    Branch { b: usize, step: usize },
}

const TRUNK_A_LEN: usize = 70_000;
const TRUNK_B_LEN: usize = 20_000;
const ORPHAN_C_LEN: usize = 2_000;
const NUM_BRANCHES: usize = 160;
const BRANCH_LEN: usize = 50;
const TRUNK_B_MERGE_SRC: usize = 10_000;
const TRUNK_A_CROSS_ROOT_MERGE_AT: usize = 50_000;

fn branch_fork_idx(b: usize) -> usize {
    100 + b * 400
}

/// Exact merge index into `trunk_a` for branch `b`, or `None` if unmerged.
/// - Odd `b`: unmerged (`None`).
/// - `b % 8 == 0` and `b % 8 == 2`: merged together in a 3-parent octopus merge at `fork(b_pair_hi) + 200`.
/// - `b % 8 == 4` and `b % 8 == 6`: merged individually in a 2-parent merge at `fork(b) + 200`.
fn branch_merge_idx(b: usize) -> Option<usize> {
    if b % 2 == 1 {
        return None;
    }
    match b % 8 {
        0 => Some(branch_fork_idx(b + 2) + 200),
        2 | 4 | 6 => Some(branch_fork_idx(b) + 200),
        _ => unreachable!(),
    }
}

/// Exact mathematical reachability ground truth for the 100,000-commit synthetic DAG.
fn synthetic_is_ancestor(anc: SyntheticNode, desc: SyntheticNode) -> bool {
    match (anc, desc) {
        (SyntheticNode::TrunkA(i), SyntheticNode::TrunkA(j)) => i <= j,
        (SyntheticNode::TrunkA(i), SyntheticNode::Branch { b, .. }) => i <= branch_fork_idx(b),
        (SyntheticNode::TrunkA(_), SyntheticNode::TrunkB(_) | SyntheticNode::OrphanC(_)) => false,

        (SyntheticNode::TrunkB(i), SyntheticNode::TrunkB(j)) => i <= j,
        (SyntheticNode::TrunkB(i), SyntheticNode::TrunkA(j)) => {
            i <= TRUNK_B_MERGE_SRC && j >= TRUNK_A_CROSS_ROOT_MERGE_AT
        }
        (SyntheticNode::TrunkB(i), SyntheticNode::Branch { b, .. }) => {
            i <= TRUNK_B_MERGE_SRC && branch_fork_idx(b) >= TRUNK_A_CROSS_ROOT_MERGE_AT
        }
        (SyntheticNode::TrunkB(_), SyntheticNode::OrphanC(_)) => false,

        (SyntheticNode::OrphanC(i), SyntheticNode::OrphanC(j)) => i <= j,
        (SyntheticNode::OrphanC(_), _) => false,

        (SyntheticNode::Branch { b: b1, step: s1 }, SyntheticNode::Branch { b: b2, step: s2 }) => {
            if b1 == b2 {
                s1 <= s2
            } else {
                branch_merge_idx(b1).is_some_and(|m| m <= branch_fork_idx(b2))
            }
        }
        (SyntheticNode::Branch { b, .. }, SyntheticNode::TrunkA(j)) => {
            branch_merge_idx(b).is_some_and(|m| m <= j)
        }
        (SyntheticNode::Branch { .. }, SyntheticNode::TrunkB(_) | SyntheticNode::OrphanC(_)) => {
            false
        }
    }
}

#[test]
fn g58_kdag_100k_commit_scale_and_integrity() {
    let total = TRUNK_A_LEN + TRUNK_B_LEN + ORPHAN_C_LEN + NUM_BRANCHES * BRANCH_LEN;
    assert_eq!(total, 100_000);

    let mut edges: Vec<(String, Vec<String>)> = Vec::with_capacity(total);
    let mut trunk_a_oids: Vec<String> = Vec::with_capacity(TRUNK_A_LEN);
    let mut trunk_b_oids: Vec<String> = Vec::with_capacity(TRUNK_B_LEN);
    let mut orphan_c_oids: Vec<String> = Vec::with_capacity(ORPHAN_C_LEN);
    let mut branch_oids: Vec<Vec<String>> = vec![Vec::new(); NUM_BRANCHES];

    // Root 1 (`trunk_b`): 20,000 commits.
    for i in 0..TRUNK_B_LEN {
        let oid = format!("b{i:039x}");
        let parents = if i == 0 {
            vec![]
        } else {
            vec![trunk_b_oids[i - 1].clone()]
        };
        trunk_b_oids.push(oid.clone());
        edges.push((oid, parents));
    }

    // Root 2 (`orphan_c`): 2,000 completely disconnected commits.
    for i in 0..ORPHAN_C_LEN {
        let oid = format!("c{i:039x}");
        let parents = if i == 0 {
            vec![]
        } else {
            vec![orphan_c_oids[i - 1].clone()]
        };
        orphan_c_oids.push(oid.clone());
        edges.push((oid, parents));
    }

    // Precompute merge-in schedule onto `trunk_a`.
    let mut merges_at: HashMap<usize, Vec<usize>> = HashMap::new();
    for b in 0..NUM_BRANCHES {
        if let Some(m) = branch_merge_idx(b) {
            merges_at.entry(m).or_default().push(b);
        }
    }
    let mut fork_at: HashMap<usize, usize> = HashMap::new();
    for b in 0..NUM_BRANCHES {
        fork_at.insert(branch_fork_idx(b), b);
    }

    // Root 0 (`trunk_a`): 70,000 commits + 160 branches x 50 commits (8,000 commits).
    for i in 0..TRUNK_A_LEN {
        let oid = format!("a{i:039x}");
        let mut parents = Vec::new();
        if i > 0 {
            parents.push(trunk_a_oids[i - 1].clone());
        }
        if i == TRUNK_A_CROSS_ROOT_MERGE_AT {
            parents.push(trunk_b_oids[TRUNK_B_MERGE_SRC].clone());
        }
        if let Some(merged_branches) = merges_at.get(&i) {
            for &b in merged_branches {
                parents.push(branch_oids[b][BRANCH_LEN - 1].clone());
            }
        }
        trunk_a_oids.push(oid.clone());
        edges.push((oid, parents));

        if let Some(&b) = fork_at.get(&i) {
            let mut prev = trunk_a_oids[i].clone();
            let mut chain = Vec::with_capacity(BRANCH_LEN);
            for step in 0..BRANCH_LEN {
                let foid = format!("f{b:04x}{step:035x}");
                edges.push((foid.clone(), vec![prev]));
                chain.push(foid.clone());
                prev = foid;
            }
            branch_oids[b] = chain;
        }
    }
    assert_eq!(edges.len(), 100_000);

    let t_build = Instant::now();
    let dag = KineticDag::from_edges(&edges);
    let build_ms = t_build.elapsed().as_millis();
    assert_eq!(dag.len(), 100_000);
    assert!(
        dag.verify_integrity().is_ok(),
        "100k-commit K-DAG failed verify_integrity: {:?}",
        dag.verify_integrity()
    );

    let segments = dag.linear_segments();
    assert!(
        segments.len() < 1_000,
        "100k-commit K-DAG should compress into <1,000 linear segments, got {}",
        segments.len()
    );
    let covered: usize = segments.iter().map(|s| s.length as usize).sum();
    assert_eq!(
        covered, 100_000,
        "linear segments must partition all 100,000 commits"
    );

    let oid_of = |node: SyntheticNode| -> &str {
        match node {
            SyntheticNode::TrunkA(i) => &trunk_a_oids[i],
            SyntheticNode::TrunkB(i) => &trunk_b_oids[i],
            SyntheticNode::OrphanC(i) => &orphan_c_oids[i],
            SyntheticNode::Branch { b, step } => &branch_oids[b][step],
        }
    };

    // Execute 10,000 deterministic mixed ancestry queries (positive & negative across
    // linear chains, 2-parent merges, 3-parent octopus merges, cross-root merges, and orphan roots).
    let mut rng = XorShift64::new(0x0100_5858_dead_beef);
    let pick_node = |rng: &mut XorShift64| -> SyntheticNode {
        match rng.next_usize(10) {
            0..=3 => SyntheticNode::TrunkA(rng.next_usize(TRUNK_A_LEN)),
            4..=5 => SyntheticNode::TrunkB(rng.next_usize(TRUNK_B_LEN)),
            6 => SyntheticNode::OrphanC(rng.next_usize(ORPHAN_C_LEN)),
            _ => SyntheticNode::Branch {
                b: rng.next_usize(NUM_BRANCHES),
                step: rng.next_usize(BRANCH_LEN),
            },
        }
    };

    let t_query = Instant::now();
    let mut positives = 0usize;
    let mut negatives = 0usize;
    for q in 0..10_000usize {
        let (a, d) = if q < 1_500 {
            // Explicitly stress cross-merge branch -> trunk_a boundary (both before & at/after merge).
            let b = (q * 2) % NUM_BRANCHES;
            let step = rng.next_usize(BRANCH_LEN);
            let target = match branch_merge_idx(b) {
                Some(m) if q % 2 == 0 => m + rng.next_usize(TRUNK_A_LEN - m),
                Some(m) => rng.next_usize(m),
                None => rng.next_usize(TRUNK_A_LEN),
            };
            (
                SyntheticNode::Branch { b, step },
                SyntheticNode::TrunkA(target),
            )
        } else if q < 2_500 {
            // Stress cross-root merge boundary (`trunk_b[10_000]` -> `trunk_a[50_000]`).
            let bi = if q % 2 == 0 {
                rng.next_usize(TRUNK_B_MERGE_SRC + 1)
            } else {
                TRUNK_B_MERGE_SRC + 1 + rng.next_usize(TRUNK_B_LEN - TRUNK_B_MERGE_SRC - 1)
            };
            let aj = if q % 3 == 0 {
                rng.next_usize(TRUNK_A_CROSS_ROOT_MERGE_AT)
            } else {
                TRUNK_A_CROSS_ROOT_MERGE_AT
                    + rng.next_usize(TRUNK_A_LEN - TRUNK_A_CROSS_ROOT_MERGE_AT)
            };
            (SyntheticNode::TrunkB(bi), SyntheticNode::TrunkA(aj))
        } else {
            (pick_node(&mut rng), pick_node(&mut rng))
        };

        let expected = synthetic_is_ancestor(a, d);
        let actual = dag.is_ancestor(oid_of(a), oid_of(d));
        assert_eq!(
            actual, expected,
            "100k K-DAG ancestry mismatch at query #{q}"
        );
        if expected {
            positives += 1;
        } else {
            negatives += 1;
        }
    }
    let query_ms = t_query.elapsed().as_millis();

    assert!(
        positives > 1_000,
        "expected >1,000 positive queries, got {positives}"
    );
    assert!(
        negatives > 1_000,
        "expected >1,000 negative queries, got {negatives}"
    );
    eprintln!(
        "G58 100k K-DAG: build={build_ms}ms queries_10k={query_ms}ms pos={positives} neg={negatives} segments={}",
        segments.len()
    );
}
