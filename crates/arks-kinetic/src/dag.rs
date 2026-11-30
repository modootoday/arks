//! `K-DAG`: Segmented Topological Interval Commit-Graph & Changed-Path Bloom Filters.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §6.2.
//!
//! Clean-room graph acceleration structure combining:
//! - Topological generation numbers (`gen(parent) < gen(child)`) for O(1) negative pruning;
//! - First-parent spanning-tree Euler intervals `[entry, exit]` for O(1) positive ancestry hits;
//! - Linear-segment decomposition (`segment_id`, `has_merge_ancestor`) for O(1) negative hits on
//!   merge-free chains;
//! - Compact 128-bit double-hashed Changed-Path Bloom Filters per commit for sub-millisecond
//!   `file(...)` and `absorb` ancestry scans.

use crate::atomic::write_atomic;
use crate::error::KineticError;
use crate::format::{dag_dir, ensure_kinetic_layout};
use arks_object::{Commit, ObjectKind, Tree};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;

/// Compact 128-bit Bloom filter over modified repository path prefixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PathBloom {
    pub lo: u64,
    pub hi: u64,
}

impl PathBloom {
    /// Insert `path` and every parent directory prefix (e.g. `src/a/b.rs` -> `src`, `src/a`, `src/a/b.rs`).
    pub fn insert_path(&mut self, path: &str) {
        self.insert_raw(path);
        let mut cur = path;
        while let Some(slash) = cur.rfind('/') {
            cur = &cur[..slash];
            if !cur.is_empty() {
                self.insert_raw(cur);
            }
        }
    }

    fn insert_raw(&mut self, token: &str) {
        let (h1, h2) = fnv1a_pair(token.as_bytes());
        for k in 0..4u64 {
            let bit = (h1.wrapping_add(k.wrapping_mul(h2))) & 127;
            if bit < 64 {
                self.lo |= 1u64 << bit;
            } else {
                self.hi |= 1u64 << (bit - 64);
            }
        }
    }

    /// True if `path` may have been modified in this commit (zero false negatives).
    pub fn may_contain(&self, path: &str) -> bool {
        if self.lo == 0 && self.hi == 0 {
            return false;
        }
        let (h1, h2) = fnv1a_pair(path.as_bytes());
        for k in 0..4u64 {
            let bit = (h1.wrapping_add(k.wrapping_mul(h2))) & 127;
            let set = if bit < 64 {
                (self.lo & (1u64 << bit)) != 0
            } else {
                (self.hi & (1u64 << (bit - 64))) != 0
            };
            if !set {
                return false;
            }
        }
        true
    }
}

fn fnv1a_pair(bytes: &[u8]) -> (u64, u64) {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for &b in bytes {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_mul(0x9e3779b97f4a7c15);
        h2 ^= u64::from(b).wrapping_add(0x517cc1b727220a95);
    }
    (h1, h2 | 1)
}

/// Compact indexed commit node inside `KineticDag`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagNode {
    pub oid: String,
    pub tree_oid: String,
    pub parents: Vec<u32>,
    /// Topological generation (`1` for roots; `max(parent.generation) + 1`).
    pub generation: u32,
    /// First-parent spanning-tree DFS entry timestamp (`tin`).
    pub entry: u32,
    /// First-parent spanning-tree DFS exit timestamp (`tout`).
    pub exit: u32,
    /// True iff this node or any ancestor reachable from it has `parents.len() > 1`.
    pub has_merge_ancestor: bool,
    /// 128-bit changed-path Bloom filter vs first parent.
    pub changed_paths: PathBloom,
}

/// Compact wire-friendly linear segment header for lazy `K-DAG` streaming (`arks-kinetic-v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagSegmentHeader {
    pub segment_id: u32,
    pub head_oid: String,
    pub base_oid: String,
    pub length: u32,
    pub min_generation: u32,
    pub max_generation: u32,
    pub parent_segments: Vec<u32>,
}

/// Segmented Interval Commit-Graph index supporting O(1) amortized ancestry checks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KineticDag {
    pub version: u32,
    pub nodes: Vec<DagNode>,
    #[serde(skip)]
    oid_to_idx: HashMap<String, u32>,
    #[serde(skip)]
    children_map: Vec<Vec<u32>>,
}

impl KineticDag {
    pub const FORMAT_VERSION: u32 = 1;

    /// Build a complete `KineticDag` from all commits reachable from `heads`.
    pub fn build_from_repo(repo: &Repository, heads: &[Oid]) -> Result<Self, KineticError> {
        Self::build_from_repo_with_bloom(repo, heads, true)
    }

    /// Build a `KineticDag` with optional changed-path Bloom filter extraction.
    pub fn build_from_repo_with_bloom(
        repo: &Repository,
        heads: &[Oid],
        compute_bloom: bool,
    ) -> Result<Self, KineticError> {
        let mut raw_commits: HashMap<Oid, Commit> = HashMap::new();
        let mut queue: VecDeque<Oid> = VecDeque::new();
        for &h in heads {
            if raw_commits.contains_key(&h) {
                continue;
            }
            if let Ok(raw) = repo.get_object(&h) {
                if raw.kind == ObjectKind::Commit {
                    if let Ok(c) = Commit::decode(&raw.payload) {
                        queue.push_back(h);
                        raw_commits.insert(h, c);
                    }
                }
            }
        }

        while let Some(oid) = queue.pop_front() {
            let parents = match raw_commits.get(&oid) {
                Some(c) => c.parents.clone(),
                None => continue,
            };
            for p in parents {
                if raw_commits.contains_key(&p) {
                    continue;
                }
                if let Ok(raw) = repo.get_object(&p) {
                    if raw.kind == ObjectKind::Commit {
                        if let Ok(c) = Commit::decode(&raw.payload) {
                            queue.push_back(p);
                            raw_commits.insert(p, c);
                        }
                    }
                }
            }
        }

        // Compute deterministic topological order (parents before children).
        let mut indegree: HashMap<Oid, usize> = HashMap::with_capacity(raw_commits.len());
        let mut kids: HashMap<Oid, Vec<Oid>> = HashMap::with_capacity(raw_commits.len());
        for (&oid, c) in &raw_commits {
            let mut valid_parents = 0usize;
            for &p in &c.parents {
                if raw_commits.contains_key(&p) {
                    valid_parents += 1;
                    kids.entry(p).or_default().push(oid);
                }
            }
            indegree.insert(oid, valid_parents);
        }

        let mut ready: BTreeSet<String> = BTreeSet::new();
        let mut hex_to_oid: HashMap<String, Oid> = HashMap::with_capacity(raw_commits.len());
        for (&oid, &deg) in &indegree {
            let hex = oid.to_hex();
            hex_to_oid.insert(hex.clone(), oid);
            if deg == 0 {
                ready.insert(hex);
            }
        }

        let mut topo: Vec<Oid> = Vec::with_capacity(raw_commits.len());
        while let Some(first_hex) = ready.iter().next().cloned() {
            ready.remove(&first_hex);
            let Some(&oid) = hex_to_oid.get(&first_hex) else {
                continue;
            };
            topo.push(oid);
            if let Some(children) = kids.get(&oid) {
                for &child in children {
                    if let Some(d) = indegree.get_mut(&child) {
                        *d = d.saturating_sub(1);
                        if *d == 0 {
                            ready.insert(child.to_hex());
                        }
                    }
                }
            }
        }

        let oid_kind = match repo.object_format() {
            arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
            arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
        };

        let mut oid_to_idx: HashMap<String, u32> = HashMap::with_capacity(topo.len());
        let mut nodes: Vec<DagNode> = Vec::with_capacity(topo.len());

        for oid in &topo {
            let idx = nodes.len() as u32;
            let hex = oid.to_hex();
            oid_to_idx.insert(hex.clone(), idx);

            let Some(commit) = raw_commits.get(oid) else {
                continue;
            };
            let mut parent_indices = Vec::with_capacity(commit.parents.len());
            let mut max_parent_gen = 0u32;
            let mut has_merge_anc = commit.parents.len() > 1;
            for p in &commit.parents {
                if let Some(&pidx) = oid_to_idx.get(&p.to_hex()) {
                    parent_indices.push(pidx);
                    let pnode = &nodes[pidx as usize];
                    max_parent_gen = max_parent_gen.max(pnode.generation);
                    has_merge_anc |= pnode.has_merge_ancestor;
                }
            }

            let changed_paths = if compute_bloom {
                let first_parent_tree = commit
                    .parents
                    .first()
                    .and_then(|p| raw_commits.get(p))
                    .map(|pc| pc.tree);
                compute_changed_paths_bloom(repo, oid_kind, first_parent_tree, commit.tree)
            } else {
                PathBloom::default()
            };

            nodes.push(DagNode {
                oid: hex,
                tree_oid: commit.tree.to_hex(),
                parents: parent_indices,
                generation: max_parent_gen.saturating_add(1),
                entry: 0,
                exit: 0,
                has_merge_ancestor: has_merge_anc,
                changed_paths,
            });
        }

        let mut dag = Self {
            version: Self::FORMAT_VERSION,
            nodes,
            oid_to_idx,
            children_map: Vec::new(),
        };
        dag.rebuild_derived_indexes();
        Ok(dag)
    }

    /// Build a synthetic in-memory `KineticDag` directly from `(oid, parent_oids)` edges
    /// (ideal for ultra-fast scale tests and lazy segment reconstruction).
    pub fn from_edges(edges: &[(String, Vec<String>)]) -> Self {
        let mut oid_to_idx: HashMap<String, u32> = HashMap::with_capacity(edges.len());
        let mut nodes: Vec<DagNode> = Vec::with_capacity(edges.len());

        for (oid, parents) in edges {
            let idx = nodes.len() as u32;
            oid_to_idx.insert(oid.clone(), idx);
            let mut pids = Vec::with_capacity(parents.len());
            let mut max_gen = 0u32;
            let mut has_merge = parents.len() > 1;
            for p in parents {
                if let Some(&pidx) = oid_to_idx.get(p) {
                    pids.push(pidx);
                    max_gen = max_gen.max(nodes[pidx as usize].generation);
                    has_merge |= nodes[pidx as usize].has_merge_ancestor;
                }
            }
            nodes.push(DagNode {
                oid: oid.clone(),
                tree_oid: String::new(),
                parents: pids,
                generation: max_gen.saturating_add(1),
                entry: 0,
                exit: 0,
                has_merge_ancestor: has_merge,
                changed_paths: PathBloom::default(),
            });
        }

        let mut dag = Self {
            version: Self::FORMAT_VERSION,
            nodes,
            oid_to_idx,
            children_map: Vec::new(),
        };
        dag.rebuild_derived_indexes();
        dag
    }

    /// Persist the `K-DAG` index atomically under `.git/arks/kinetic/dag/index.json`.
    pub fn save(&self, common_dir: &Path) -> Result<(), KineticError> {
        ensure_kinetic_layout(common_dir)?;
        let path = dag_dir(common_dir).join("index.json");
        let bytes = serde_json::to_vec(self)?;
        write_atomic(&path, &bytes)
    }

    /// Load persisted `K-DAG` index if present.
    pub fn load(common_dir: &Path) -> Result<Option<Self>, KineticError> {
        let path = dag_dir(common_dir).join("index.json");
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        let mut dag: Self = serde_json::from_slice(&bytes)?;
        dag.rebuild_derived_indexes();
        Ok(Some(dag))
    }

    /// Rebuild transient lookup tables and iterative first-parent Euler `[entry, exit]` intervals.
    pub fn rebuild_derived_indexes(&mut self) {
        let n = self.nodes.len();
        self.oid_to_idx.clear();
        self.oid_to_idx.reserve(n);
        self.children_map = vec![Vec::new(); n];
        let mut fp_children: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut roots: Vec<u32> = Vec::new();

        for (i, node) in self.nodes.iter().enumerate() {
            let idx = i as u32;
            self.oid_to_idx.insert(node.oid.clone(), idx);
            if let Some(&first_p) = node.parents.first() {
                if (first_p as usize) < n {
                    fp_children[first_p as usize].push(idx);
                } else {
                    roots.push(idx);
                }
            } else {
                roots.push(idx);
            }
            for &p in &node.parents {
                if (p as usize) < n {
                    self.children_map[p as usize].push(idx);
                }
            }
        }

        // Iterative DFS (zero stack-overflow risk even on 100k-deep linear chains!).
        let mut timer: u32 = 0;
        let mut stack: Vec<(u32, usize)> = Vec::new();
        for root in roots {
            timer = timer.saturating_add(1);
            self.nodes[root as usize].entry = timer;
            stack.push((root, 0));
            while let Some((u, child_pos)) = stack.last_mut() {
                let u_val = *u;
                let kids = &fp_children[u_val as usize];
                if *child_pos < kids.len() {
                    let v = kids[*child_pos];
                    *child_pos += 1;
                    timer = timer.saturating_add(1);
                    self.nodes[v as usize].entry = timer;
                    stack.push((v, 0));
                } else {
                    self.nodes[u_val as usize].exit = timer;
                    stack.pop();
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn index_of(&self, oid_hex: &str) -> Option<u32> {
        self.oid_to_idx.get(oid_hex).copied()
    }

    pub fn node(&self, oid_hex: &str) -> Option<&DagNode> {
        self.index_of(oid_hex).map(|i| &self.nodes[i as usize])
    }

    pub fn all_oids(&self) -> Vec<String> {
        self.nodes.iter().map(|n| n.oid.clone()).collect()
    }

    pub fn parents_of(&self, oid_hex: &str) -> Vec<String> {
        let Some(idx) = self.index_of(oid_hex) else {
            return Vec::new();
        };
        self.nodes[idx as usize]
            .parents
            .iter()
            .filter_map(|&p| self.nodes.get(p as usize).map(|n| n.oid.clone()))
            .collect()
    }

    pub fn children_of(&self, oid_hex: &str) -> Vec<String> {
        let Some(idx) = self.index_of(oid_hex) else {
            return Vec::new();
        };
        self.children_map
            .get(idx as usize)
            .map(|kids| {
                kids.iter()
                    .filter_map(|&c| self.nodes.get(c as usize).map(|n| n.oid.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Amortized O(1) ancestry test: true iff `ancestor_hex` is an ancestor of `descendant_hex`
    /// (reflexive: `is_ancestor(x, x) == true`).
    pub fn is_ancestor(&self, ancestor_hex: &str, descendant_hex: &str) -> bool {
        if ancestor_hex == descendant_hex {
            return self.oid_to_idx.contains_key(ancestor_hex);
        }
        let (Some(a_idx), Some(d_idx)) =
            (self.index_of(ancestor_hex), self.index_of(descendant_hex))
        else {
            return false;
        };
        self.is_ancestor_idx(a_idx, d_idx)
    }

    pub fn is_ancestor_idx(&self, a_idx: u32, d_idx: u32) -> bool {
        if a_idx == d_idx {
            return true;
        }
        let a = &self.nodes[a_idx as usize];
        let d = &self.nodes[d_idx as usize];

        // 1. O(1) generation pruning: an ancestor MUST have strictly lower generation.
        if a.generation >= d.generation {
            return false;
        }
        // 2. O(1) spanning-tree interval hit: covers all first-parent chains instantaneously.
        if a.entry <= d.entry && d.exit <= a.exit {
            return true;
        }
        // 3. O(1) merge-free negative hit: if `d` has no merge commits in its ancestry,
        //    first-parent spanning tree IS the exact ancestry relation!
        if !d.has_merge_ancestor {
            return false;
        }

        // 4. Generation-pruned search through secondary merge edges only.
        let min_gen = a.generation;
        let mut visited: HashSet<u32> = HashSet::new();
        let mut stack: Vec<u32> = vec![d_idx];
        visited.insert(d_idx);

        while let Some(u) = stack.pop() {
            let unode = &self.nodes[u as usize];
            if a.entry <= unode.entry && unode.exit <= a.exit {
                return true;
            }
            for &p in &unode.parents {
                if p == a_idx {
                    return true;
                }
                let pnode = &self.nodes[p as usize];
                if pnode.generation < min_gen {
                    continue;
                }
                if a.entry <= pnode.entry && pnode.exit <= a.exit {
                    return true;
                }
                if pnode.has_merge_ancestor && visited.insert(p) {
                    stack.push(p);
                }
            }
        }
        false
    }

    /// Return all ancestors of `seeds` (inclusive).
    pub fn ancestors_of(&self, seeds: &[String]) -> BTreeSet<String> {
        let mut visited: HashSet<u32> = HashSet::new();
        let mut stack: Vec<u32> = Vec::new();
        for s in seeds {
            if let Some(idx) = self.index_of(s) {
                if visited.insert(idx) {
                    stack.push(idx);
                }
            }
        }
        while let Some(u) = stack.pop() {
            for &p in &self.nodes[u as usize].parents {
                if visited.insert(p) {
                    stack.push(p);
                }
            }
        }
        visited
            .into_iter()
            .map(|i| self.nodes[i as usize].oid.clone())
            .collect()
    }

    /// Return all descendants of `seeds` (inclusive).
    pub fn descendants_of(&self, seeds: &[String]) -> BTreeSet<String> {
        let mut visited: HashSet<u32> = HashSet::new();
        let mut stack: Vec<u32> = Vec::new();
        for s in seeds {
            if let Some(idx) = self.index_of(s) {
                if visited.insert(idx) {
                    stack.push(idx);
                }
            }
        }
        while let Some(u) = stack.pop() {
            if let Some(kids) = self.children_map.get(u as usize) {
                for &c in kids {
                    if visited.insert(c) {
                        stack.push(c);
                    }
                }
            }
        }
        visited
            .into_iter()
            .map(|i| self.nodes[i as usize].oid.clone())
            .collect()
    }

    /// Return `heads(set)` — commits in `set` with no children in `set`.
    pub fn heads_of(&self, set: &BTreeSet<String>) -> Vec<String> {
        let mut out = Vec::new();
        for oid in set {
            let has_child_in_set = self.children_of(oid).iter().any(|c| set.contains(c));
            if !has_child_in_set {
                out.push(oid.clone());
            }
        }
        out
    }

    /// Return `roots(set)` — commits in `set` with no parents in `set`.
    pub fn roots_of(&self, set: &BTreeSet<String>) -> Vec<String> {
        let mut out = Vec::new();
        for oid in set {
            let has_parent_in_set = self.parents_of(oid).iter().any(|p| set.contains(p));
            if !has_parent_in_set {
                out.push(oid.clone());
            }
        }
        out
    }

    /// Decompose the DAG into compact flat linear segments (used for lazy segment streaming).
    pub fn linear_segments(&self) -> Vec<DagSegmentHeader> {
        let n = self.nodes.len();
        if n == 0 {
            return Vec::new();
        }
        let mut node_seg: Vec<Option<u32>> = vec![None; n];
        let mut segments: Vec<DagSegmentHeader> = Vec::new();
        let mut raw_parents: Vec<Vec<u32>> = Vec::new();

        // Walk from heads/branch-points downward grouping single-parent single-child chains.
        for i in (0..n).rev() {
            if node_seg[i].is_some() {
                continue;
            }
            let seg_id = segments.len() as u32;
            let head_idx = i as u32;
            let mut cur = head_idx;
            let mut len = 1u32;
            node_seg[cur as usize] = Some(seg_id);

            while self.nodes[cur as usize].parents.len() == 1 {
                let p = self.nodes[cur as usize].parents[0];
                let p_kids = &self.children_map[p as usize];
                if p_kids.len() == 1 && node_seg[p as usize].is_none() {
                    cur = p;
                    node_seg[cur as usize] = Some(seg_id);
                    len += 1;
                } else {
                    break;
                }
            }

            let base_node = &self.nodes[cur as usize];
            let head_node = &self.nodes[head_idx as usize];
            raw_parents.push(base_node.parents.clone());
            segments.push(DagSegmentHeader {
                segment_id: seg_id,
                head_oid: head_node.oid.clone(),
                base_oid: base_node.oid.clone(),
                length: len,
                min_generation: base_node.generation,
                max_generation: head_node.generation,
                parent_segments: Vec::new(),
            });
        }

        for (seg_idx, p_nodes) in raw_parents.into_iter().enumerate() {
            let mut psegs: BTreeSet<u32> = BTreeSet::new();
            for pn in p_nodes {
                if let Some(ps) = node_seg[pn as usize] {
                    psegs.insert(ps);
                }
            }
            segments[seg_idx].parent_segments = psegs.into_iter().collect();
        }
        segments
    }
}

fn compute_changed_paths_bloom(
    repo: &Repository,
    oid_kind: OidKind,
    parent_tree: Option<Oid>,
    commit_tree: Oid,
) -> PathBloom {
    let mut bloom = PathBloom::default();
    let _ = diff_tree_paths_into_bloom(
        repo,
        oid_kind,
        "",
        parent_tree,
        Some(commit_tree),
        &mut bloom,
    );
    bloom
}

fn load_tree_entries(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Option<Oid>,
) -> BTreeMap<String, (arks_object::TreeMode, Oid)> {
    let Some(oid) = tree_oid else {
        return BTreeMap::new();
    };
    let Ok(raw) = repo.get_object(&oid) else {
        return BTreeMap::new();
    };
    if raw.kind != ObjectKind::Tree {
        return BTreeMap::new();
    }
    let Ok(tree) = Tree::decode(&raw.payload, oid_kind) else {
        return BTreeMap::new();
    };
    tree.entries
        .into_iter()
        .map(|e| (e.name, (e.mode, e.oid)))
        .collect()
}

fn diff_tree_paths_into_bloom(
    repo: &Repository,
    oid_kind: OidKind,
    prefix: &str,
    a: Option<Oid>,
    b: Option<Oid>,
    bloom: &mut PathBloom,
) -> Result<(), KineticError> {
    if a == b {
        return Ok(());
    }
    let map_a = load_tree_entries(repo, oid_kind, a);
    let map_b = load_tree_entries(repo, oid_kind, b);
    let mut names: BTreeSet<String> = map_a.keys().cloned().collect();
    names.extend(map_b.keys().cloned());

    for name in names {
        let va = map_a.get(&name).copied();
        let vb = map_b.get(&name).copied();
        if va == vb {
            continue;
        }
        let full = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        match (va, vb) {
            (Some((ma, oa)), Some((mb, ob))) if ma.is_tree() && mb.is_tree() => {
                diff_tree_paths_into_bloom(repo, oid_kind, &full, Some(oa), Some(ob), bloom)?;
            }
            (None, Some((mb, ob))) if mb.is_tree() => {
                diff_tree_paths_into_bloom(repo, oid_kind, &full, None, Some(ob), bloom)?;
            }
            (Some((ma, oa)), None) if ma.is_tree() => {
                diff_tree_paths_into_bloom(repo, oid_kind, &full, Some(oa), None, bloom)?;
            }
            _ => {
                bloom.insert_path(&full);
            }
        }
    }
    Ok(())
}
