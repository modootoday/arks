//! `K-DAG`: Segmented Topological Interval Commit-Graph & Changed-Path Bloom Filters.
//!
//! Specs:
//! - `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §6.2
//! - `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` §5 (Gate `G58`)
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
    /// 128-bit changed-path Bloom filter (unioned across all parent trees for merges).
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
    /// Nearest strict first-parent ancestor of each node that is a merge commit (`parents.len() > 1`),
    /// or `u32::MAX` if none exists. Enables O(merges) fallback in `is_ancestor_idx` instead of
    /// stepping node-by-node through long linear chains.
    #[serde(skip)]
    fp_prev_merge: Vec<u32>,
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
        let mut dag = Self {
            version: Self::FORMAT_VERSION,
            ..Self::default()
        };
        dag.update_incremental(repo, heads, compute_bloom)?;
        Ok(dag)
    }

    /// Incrementally append commits reachable from `new_heads` that are not yet indexed,
    /// stopping BFS immediately at commits already present in `self`.
    ///
    /// Returns the number of newly added commit nodes.
    pub fn update_incremental(
        &mut self,
        repo: &Repository,
        new_heads: &[Oid],
        compute_bloom: bool,
    ) -> Result<usize, KineticError> {
        if (!self.nodes.is_empty() && self.oid_to_idx.is_empty())
            || self.children_map.len() != self.nodes.len()
            || self.fp_prev_merge.len() != self.nodes.len()
        {
            self.rebuild_lookup_tables();
        }
        if self.version == 0 {
            self.version = Self::FORMAT_VERSION;
        }

        let mut delta_commits: HashMap<Oid, Commit> = HashMap::new();
        let mut queue: VecDeque<Oid> = VecDeque::new();

        for &h in new_heads {
            if delta_commits.contains_key(&h) || self.oid_to_idx.contains_key(&h.to_hex()) {
                continue;
            }
            let Ok(raw) = repo.get_object(&h) else {
                continue;
            };
            if raw.kind != ObjectKind::Commit {
                continue;
            }
            let Ok(c) = Commit::decode(&raw.payload) else {
                continue;
            };
            queue.push_back(h);
            delta_commits.insert(h, c);
        }

        while let Some(oid) = queue.pop_front() {
            let parents = match delta_commits.get(&oid) {
                Some(c) => c.parents.clone(),
                None => continue,
            };
            for p in parents {
                if delta_commits.contains_key(&p) || self.oid_to_idx.contains_key(&p.to_hex()) {
                    continue;
                }
                let Ok(raw) = repo.get_object(&p) else {
                    continue;
                };
                if raw.kind != ObjectKind::Commit {
                    continue;
                }
                let Ok(c) = Commit::decode(&raw.payload) else {
                    continue;
                };
                queue.push_back(p);
                delta_commits.insert(p, c);
            }
        }

        if delta_commits.is_empty() {
            return Ok(0);
        }

        let topo = topo_sort_commits(&delta_commits);
        let oid_kind = match repo.object_format() {
            arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
            arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
        };

        let mut added_count = 0usize;
        self.nodes.reserve(topo.len());

        for oid in &topo {
            let hex = oid.to_hex();
            if self.oid_to_idx.contains_key(&hex) {
                continue;
            }
            let Some(commit) = delta_commits.get(oid) else {
                continue;
            };

            let mut parent_indices = Vec::with_capacity(commit.parents.len());
            let mut max_parent_gen = 0u32;
            let mut has_merge_anc = false;
            for p in &commit.parents {
                if p == oid {
                    continue;
                }
                if let Some((pidx, pnode)) = self
                    .oid_to_idx
                    .get(&p.to_hex())
                    .copied()
                    .and_then(|pidx| self.nodes.get(pidx as usize).map(|pnode| (pidx, pnode)))
                {
                    parent_indices.push(pidx);
                    max_parent_gen = max_parent_gen.max(pnode.generation);
                    has_merge_anc |= pnode.has_merge_ancestor;
                }
            }
            has_merge_anc |= parent_indices.len() > 1;

            let changed_paths = if compute_bloom {
                compute_changed_paths_bloom(
                    repo,
                    oid_kind,
                    &commit.parents,
                    |p| resolve_parent_tree(repo, &delta_commits, &self.oid_to_idx, &self.nodes, p),
                    commit.tree,
                )
            } else {
                PathBloom::default()
            };

            let idx = u32::try_from(self.nodes.len()).map_err(|_| {
                KineticError::InvalidFormat("K-DAG node count exceeds u32 capacity".to_string())
            })?;
            self.nodes.push(DagNode {
                oid: hex.clone(),
                tree_oid: commit.tree.to_hex(),
                parents: parent_indices,
                generation: max_parent_gen.saturating_add(1),
                entry: 0,
                exit: 0,
                has_merge_ancestor: has_merge_anc,
                changed_paths,
            });
            self.oid_to_idx.insert(hex, idx);
            added_count += 1;
        }

        self.version = Self::FORMAT_VERSION;
        if added_count > 0 {
            self.rebuild_derived_indexes();
        }
        Ok(added_count)
    }

    /// Build a synthetic in-memory `KineticDag` directly from `(oid, parent_oids)` edges
    /// (ideal for ultra-fast scale tests and lazy segment reconstruction).
    pub fn from_edges(edges: &[(String, Vec<String>)]) -> Self {
        let mut oid_to_idx: HashMap<String, u32> = HashMap::with_capacity(edges.len());
        let mut nodes: Vec<DagNode> = Vec::with_capacity(edges.len());

        for (oid, parents) in edges {
            if oid_to_idx.contains_key(oid) {
                continue;
            }
            let Ok(idx) = u32::try_from(nodes.len()) else {
                break;
            };
            let mut pids = Vec::with_capacity(parents.len());
            let mut max_gen = 0u32;
            let mut has_merge = false;
            for p in parents {
                if p == oid {
                    continue;
                }
                if let Some((pidx, pnode)) = oid_to_idx
                    .get(p)
                    .copied()
                    .and_then(|pidx| nodes.get(pidx as usize).map(|pnode| (pidx, pnode)))
                {
                    pids.push(pidx);
                    max_gen = max_gen.max(pnode.generation);
                    has_merge |= pnode.has_merge_ancestor;
                }
            }
            has_merge |= pids.len() > 1;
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
            oid_to_idx.insert(oid.clone(), idx);
        }

        let mut dag = Self {
            version: Self::FORMAT_VERSION,
            nodes,
            oid_to_idx,
            children_map: Vec::new(),
            fp_prev_merge: Vec::new(),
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

    /// Load persisted `K-DAG` index if present, repopulating transient lookup tables without
    /// overwriting persisted Euler intervals so [`Self::verify_integrity`] can inspect them.
    pub fn load(common_dir: &Path) -> Result<Option<Self>, KineticError> {
        let path = dag_dir(common_dir).join("index.json");
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        let mut dag: Self = serde_json::from_slice(&bytes)?;
        dag.rebuild_lookup_tables();
        Ok(Some(dag))
    }

    /// Verify all structural and algebraic invariants of this `KineticDag`.
    ///
    /// Returns `Err(KineticError::InvalidFormat(_))` on any detected corruption:
    /// - Unsupported format version (`version != FORMAT_VERSION` when non-empty or non-zero);
    /// - Duplicate commit OIDs or inconsistent `oid_to_idx` lookup table;
    /// - Out-of-bounds parent index, self-parent edge, zero generation, or non-strictly
    ///   increasing generation (`parent.generation >= node.generation`, proving acyclicity);
    /// - Violated `has_merge_ancestor` invariant;
    /// - Invalid, duplicate, or non-laminar first-parent Euler `[entry, exit]` intervals.
    pub fn verify_integrity(&self) -> Result<(), KineticError> {
        if (!self.nodes.is_empty() || self.version != 0) && self.version != Self::FORMAT_VERSION {
            return Err(KineticError::InvalidFormat(format!(
                "unsupported K-DAG format version {} (expected {})",
                self.version,
                Self::FORMAT_VERSION
            )));
        }

        let n = self.nodes.len();
        let mut seen_oids: HashSet<&str> = HashSet::with_capacity(n);
        for (i, node) in self.nodes.iter().enumerate() {
            if !seen_oids.insert(node.oid.as_str()) {
                return Err(KineticError::InvalidFormat(format!(
                    "duplicate commit OID `{}` at K-DAG node {i}",
                    node.oid
                )));
            }
        }

        if self.oid_to_idx.len() != n {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG lookup table length mismatch: oid_to_idx has {} entries for {} nodes",
                self.oid_to_idx.len(),
                n
            )));
        }

        let mut seen_entries: HashSet<u32> = HashSet::with_capacity(n);
        for (i, node) in self.nodes.iter().enumerate() {
            let expected_idx = u32::try_from(i).map_err(|_| {
                KineticError::InvalidFormat(format!("K-DAG node index {i} overflows u32"))
            })?;
            if self.oid_to_idx.get(&node.oid).copied() != Some(expected_idx) {
                return Err(KineticError::InvalidFormat(format!(
                    "K-DAG lookup table mismatch for OID `{}` at node {i}",
                    node.oid
                )));
            }

            if node.generation == 0 {
                return Err(KineticError::InvalidFormat(format!(
                    "K-DAG node {i} ({}) has invalid generation 0",
                    node.oid
                )));
            }

            let mut expected_merge_anc = node.parents.len() > 1;
            for &p_idx in &node.parents {
                let p_usize = p_idx as usize;
                let Some(pnode) = self.nodes.get(p_usize) else {
                    return Err(KineticError::InvalidFormat(format!(
                        "K-DAG node {i} ({}) references out-of-bounds parent index {p_idx} (len={n})",
                        node.oid
                    )));
                };
                if p_usize == i {
                    return Err(KineticError::InvalidFormat(format!(
                        "K-DAG node {i} ({}) contains self-parent cycle",
                        node.oid
                    )));
                }
                if pnode.generation >= node.generation {
                    return Err(KineticError::InvalidFormat(format!(
                        "K-DAG node {i} ({}) generation {} is not strictly greater than parent {p_idx} generation {}",
                        node.oid, node.generation, pnode.generation
                    )));
                }
                expected_merge_anc |= pnode.has_merge_ancestor;
            }

            if node.has_merge_ancestor != expected_merge_anc {
                return Err(KineticError::InvalidFormat(format!(
                    "K-DAG node {i} ({}) has_merge_ancestor={} does not match expected {}",
                    node.oid, node.has_merge_ancestor, expected_merge_anc
                )));
            }

            if node.entry == 0 || node.entry > node.exit {
                return Err(KineticError::InvalidFormat(format!(
                    "K-DAG node {i} ({}) has invalid Euler interval [{}, {}]",
                    node.oid, node.entry, node.exit
                )));
            }
            if !seen_entries.insert(node.entry) {
                return Err(KineticError::InvalidFormat(format!(
                    "K-DAG node {i} ({}) duplicates Euler entry timestamp {}",
                    node.oid, node.entry
                )));
            }

            if let Some((fp, fp_node)) = node
                .parents
                .first()
                .copied()
                .and_then(|fp| self.nodes.get(fp as usize).map(|n| (fp, n)))
                .filter(|(_, fp_node)| !(fp_node.entry <= node.entry && node.exit <= fp_node.exit))
            {
                return Err(KineticError::InvalidFormat(format!(
                    "K-DAG node {i} ({}) Euler interval [{}, {}] is not nested inside first parent {fp} [{}, {}]",
                    node.oid, node.entry, node.exit, fp_node.entry, fp_node.exit
                )));
            }
        }

        // Verify first-parent Euler intervals form a valid laminar spanning forest so
        // sibling/unrelated intervals can never overlap or falsely nest.
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_unstable_by_key(|&i| self.nodes.get(i).map_or(0, |node| node.entry));
        let mut open_stack: Vec<(usize, u32)> = Vec::new();
        for idx in order {
            let Some(node) = self.nodes.get(idx) else {
                continue;
            };
            while let Some(&(_, top_exit)) = open_stack.last() {
                if top_exit < node.entry {
                    open_stack.pop();
                } else {
                    break;
                }
            }
            let expected_fp = node.parents.first().map(|&p| p as usize);
            match (expected_fp, open_stack.last().copied()) {
                (None, None) => {}
                (Some(fp), Some((top_idx, top_exit))) if top_idx == fp && node.exit <= top_exit => {
                }
                _ => {
                    return Err(KineticError::InvalidFormat(format!(
                        "K-DAG node {idx} ({}) Euler interval [{}, {}] violates spanning-forest nesting",
                        node.oid, node.entry, node.exit
                    )));
                }
            }
            open_stack.push((idx, node.exit));
        }

        Ok(())
    }

    /// Load a persisted `K-DAG` index and incrementally catch up to `heads`,
    /// automatically falling back to a full rebuild if the persisted index is missing,
    /// corrupt, or fails [`Self::verify_integrity`].
    pub fn load_or_rebuild(
        common_dir: &Path,
        repo: &Repository,
        heads: &[Oid],
    ) -> Result<Self, KineticError> {
        match Self::load(common_dir) {
            Ok(Some(mut dag)) if dag.verify_integrity().is_ok() => {
                dag.update_incremental(repo, heads, true)?;
                Ok(dag)
            }
            _ => Self::build_from_repo(repo, heads),
        }
    }

    /// Rebuild transient lookup tables (`oid_to_idx` and `children_map`) without altering
    /// persisted Euler intervals.
    pub fn rebuild_lookup_tables(&mut self) {
        let n = self.nodes.len();
        self.oid_to_idx.clear();
        self.oid_to_idx.reserve(n);
        self.children_map = vec![Vec::new(); n];

        for (i, node) in self.nodes.iter().enumerate() {
            let Ok(idx) = u32::try_from(i) else {
                break;
            };
            self.oid_to_idx.insert(node.oid.clone(), idx);
            for &p in &node.parents {
                if let Some(kids) = self
                    .children_map
                    .get_mut(p as usize)
                    .filter(|kids| kids.last() != Some(&idx))
                {
                    kids.push(idx);
                }
            }
        }

        self.fp_prev_merge = vec![u32::MAX; n];
        let mut state = vec![0u8; n];
        let mut chain: Vec<usize> = Vec::new();
        for start in 0..n {
            if state[start] != 0 {
                continue;
            }
            chain.clear();
            let mut cur = start;
            let mut base_merge = u32::MAX;
            loop {
                state[cur] = 1;
                chain.push(cur);
                let Some(&fp) = self.nodes.get(cur).and_then(|node| node.parents.first()) else {
                    break;
                };
                let fp_usize = fp as usize;
                if fp_usize >= n || fp_usize == cur {
                    break;
                }
                match state[fp_usize] {
                    0 => cur = fp_usize,
                    2 => {
                        base_merge = if self
                            .nodes
                            .get(fp_usize)
                            .is_some_and(|node| node.parents.len() > 1)
                        {
                            fp
                        } else {
                            self.fp_prev_merge[fp_usize]
                        };
                        break;
                    }
                    _ => break, // Cycle guard on corrupt in-memory graphs.
                }
            }
            let mut anc_merge = base_merge;
            while let Some(u) = chain.pop() {
                self.fp_prev_merge[u] = anc_merge;
                state[u] = 2;
                if self.nodes.get(u).is_some_and(|node| node.parents.len() > 1)
                    && let Ok(u32_idx) = u32::try_from(u)
                {
                    anc_merge = u32_idx;
                }
            }
        }
    }

    /// Rebuild transient lookup tables and iterative first-parent Euler `[entry, exit]` intervals.
    pub fn rebuild_derived_indexes(&mut self) {
        self.rebuild_lookup_tables();
        let n = self.nodes.len();
        let mut fp_children: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut roots: Vec<u32> = Vec::new();

        for (i, node) in self.nodes.iter().enumerate() {
            let Ok(idx) = u32::try_from(i) else {
                break;
            };
            if let Some(kids) = node
                .parents
                .first()
                .copied()
                .filter(|&first_p| first_p != idx)
                .and_then(|first_p| fp_children.get_mut(first_p as usize))
            {
                kids.push(idx);
            } else {
                roots.push(idx);
            }
        }

        for node in &mut self.nodes {
            node.entry = 0;
            node.exit = 0;
        }

        // Iterative DFS (zero stack-overflow risk even on 100k-deep linear chains;
        // visited-guarded so corrupted cyclic graphs always terminate cleanly).
        let mut visited = vec![false; n];
        let mut timer: u32 = 0;
        let mut stack: Vec<(u32, usize)> = Vec::new();
        for root in roots {
            let root_usize = root as usize;
            let Some(seen) = visited.get_mut(root_usize) else {
                continue;
            };
            if *seen {
                continue;
            }
            *seen = true;
            timer = timer.saturating_add(1);
            if let Some(node) = self.nodes.get_mut(root_usize) {
                node.entry = timer;
            }
            stack.push((root, 0));
            while let Some((u, child_pos)) = stack.last_mut() {
                let u_usize = *u as usize;
                let next_child = fp_children
                    .get(u_usize)
                    .and_then(|kids| kids.get(*child_pos))
                    .copied();
                if let Some(v) = next_child {
                    *child_pos += 1;
                    let v_usize = v as usize;
                    if let Some(v_seen) = visited.get_mut(v_usize).filter(|flag| !**flag) {
                        *v_seen = true;
                        timer = timer.saturating_add(1);
                        if let Some(node) = self.nodes.get_mut(v_usize) {
                            node.entry = timer;
                        }
                        stack.push((v, 0));
                    }
                } else {
                    if let Some(node) = self.nodes.get_mut(u_usize) {
                        node.exit = timer;
                    }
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
        self.index_of(oid_hex)
            .and_then(|i| self.nodes.get(i as usize))
    }

    pub fn all_oids(&self) -> Vec<String> {
        self.nodes.iter().map(|n| n.oid.clone()).collect()
    }

    pub fn parents_of(&self, oid_hex: &str) -> Vec<String> {
        let Some(node) = self.node(oid_hex) else {
            return Vec::new();
        };
        node.parents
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
            return self.node(ancestor_hex).is_some();
        }
        let (Some(a_idx), Some(d_idx)) =
            (self.index_of(ancestor_hex), self.index_of(descendant_hex))
        else {
            return false;
        };
        self.is_ancestor_idx(a_idx, d_idx)
    }

    pub fn is_ancestor_idx(&self, a_idx: u32, d_idx: u32) -> bool {
        let (Some(a), Some(d)) = (
            self.nodes.get(a_idx as usize),
            self.nodes.get(d_idx as usize),
        ) else {
            return false;
        };
        if a_idx == d_idx {
            return true;
        }

        // 1. O(1) generation pruning: an ancestor MUST have strictly lower generation.
        if a.generation >= d.generation {
            return false;
        }
        // 2. O(1) spanning-tree interval hit: covers all first-parent chains instantaneously.
        if interval_contains(a, d) {
            return true;
        }
        // 3. O(1) merge-free negative hit: if `d` has no merge commits in its ancestry,
        //    first-parent spanning tree IS the exact ancestry relation!
        if !d.has_merge_ancestor {
            return false;
        }

        // 4. Generation-pruned merge-jump search through secondary merge edges only.
        // Because step (2) already checks the entire first-parent spine via Euler intervals,
        // we jump directly from merge commit to merge commit using `fp_prev_merge` in O(merges).
        let min_gen = a.generation;
        if self.fp_prev_merge.len() == self.nodes.len() {
            let nearest_fp_merge = |u: u32, node: &DagNode| -> Option<u32> {
                if node.parents.len() > 1 {
                    Some(u)
                } else {
                    self.fp_prev_merge
                        .get(u as usize)
                        .copied()
                        .filter(|&m| m != u32::MAX)
                }
            };
            let Some(start_m) = nearest_fp_merge(d_idx, d) else {
                return false;
            };
            let Some(start_node) = self.nodes.get(start_m as usize) else {
                return false;
            };
            if start_node.generation < min_gen {
                return false;
            }
            let mut visited: HashSet<u32> = HashSet::new();
            let mut stack: Vec<u32> = vec![start_m];
            visited.insert(start_m);

            while let Some(m) = stack.pop() {
                let Some(mnode) = self.nodes.get(m as usize) else {
                    continue;
                };
                if let Some(&next_fp) = self.fp_prev_merge.get(m as usize)
                    && next_fp != u32::MAX
                    && self
                        .nodes
                        .get(next_fp as usize)
                        .is_some_and(|n| n.generation >= min_gen)
                    && visited.insert(next_fp)
                {
                    stack.push(next_fp);
                }
                for &p in mnode.parents.iter().skip(1) {
                    if p == a_idx {
                        return true;
                    }
                    let Some(pnode) = self.nodes.get(p as usize) else {
                        continue;
                    };
                    if pnode.generation < min_gen {
                        continue;
                    }
                    if interval_contains(a, pnode) {
                        return true;
                    }
                    if pnode.has_merge_ancestor
                        && let Some(pm) = nearest_fp_merge(p, pnode)
                        && self
                            .nodes
                            .get(pm as usize)
                            .is_some_and(|n| n.generation >= min_gen)
                        && visited.insert(pm)
                    {
                        stack.push(pm);
                    }
                }
            }
            return false;
        }

        // Defensive fallback if `fp_prev_merge` was not populated (e.g., manually constructed struct).
        let mut visited: HashSet<u32> = HashSet::new();
        let mut stack: Vec<u32> = vec![d_idx];
        visited.insert(d_idx);

        while let Some(u) = stack.pop() {
            let Some(unode) = self.nodes.get(u as usize) else {
                continue;
            };
            if interval_contains(a, unode) {
                return true;
            }
            for &p in &unode.parents {
                if p == a_idx {
                    return true;
                }
                let Some(pnode) = self.nodes.get(p as usize) else {
                    continue;
                };
                if pnode.generation < min_gen {
                    continue;
                }
                if interval_contains(a, pnode) {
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
            let Some(idx) = self.index_of(s) else {
                continue;
            };
            if (idx as usize) < self.nodes.len() && visited.insert(idx) {
                stack.push(idx);
            }
        }
        while let Some(u) = stack.pop() {
            let Some(unode) = self.nodes.get(u as usize) else {
                continue;
            };
            for &p in &unode.parents {
                if (p as usize) < self.nodes.len() && visited.insert(p) {
                    stack.push(p);
                }
            }
        }
        visited
            .into_iter()
            .filter_map(|i| self.nodes.get(i as usize).map(|n| n.oid.clone()))
            .collect()
    }

    /// Return all descendants of `seeds` (inclusive).
    pub fn descendants_of(&self, seeds: &[String]) -> BTreeSet<String> {
        let mut visited: HashSet<u32> = HashSet::new();
        let mut stack: Vec<u32> = Vec::new();
        for s in seeds {
            let Some(idx) = self.index_of(s) else {
                continue;
            };
            if (idx as usize) < self.nodes.len() && visited.insert(idx) {
                stack.push(idx);
            }
        }
        while let Some(u) = stack.pop() {
            let Some(kids) = self.children_map.get(u as usize) else {
                continue;
            };
            for &c in kids {
                if (c as usize) < self.nodes.len() && visited.insert(c) {
                    stack.push(c);
                }
            }
        }
        visited
            .into_iter()
            .filter_map(|i| self.nodes.get(i as usize).map(|n| n.oid.clone()))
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
            if node_seg.get(i).copied().flatten().is_some() {
                continue;
            }
            let Ok(seg_id) = u32::try_from(segments.len()) else {
                break;
            };
            let Ok(head_idx) = u32::try_from(i) else {
                continue;
            };
            let mut cur = head_idx;
            let mut len = 1u32;
            if let Some(slot) = node_seg.get_mut(cur as usize) {
                *slot = Some(seg_id);
            }

            while let Some(cnode) = self.nodes.get(cur as usize) {
                if cnode.parents.len() != 1 {
                    break;
                }
                let p = cnode.parents[0];
                if p == cur {
                    break;
                }
                let p_usize = p as usize;
                let single_child = self.children_map.get(p_usize).is_some_and(|k| k.len() == 1);
                let unassigned = node_seg.get(p_usize).is_some_and(Option::is_none);
                if single_child && unassigned && self.nodes.get(p_usize).is_some() {
                    cur = p;
                    if let Some(slot) = node_seg.get_mut(p_usize) {
                        *slot = Some(seg_id);
                    }
                    len = len.saturating_add(1);
                } else {
                    break;
                }
            }

            let (Some(base_node), Some(head_node)) = (
                self.nodes.get(cur as usize),
                self.nodes.get(head_idx as usize),
            ) else {
                continue;
            };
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
                if let Some(ps) = node_seg.get(pn as usize).copied().flatten() {
                    psegs.insert(ps);
                }
            }
            if let Some(seg) = segments.get_mut(seg_idx) {
                seg.parent_segments = psegs.into_iter().collect();
            }
        }
        segments
    }
}

#[inline]
fn interval_contains(outer: &DagNode, inner: &DagNode) -> bool {
    outer.entry > 0
        && inner.entry > 0
        && outer.entry <= outer.exit
        && inner.entry <= inner.exit
        && outer.entry <= inner.entry
        && inner.exit <= outer.exit
}

/// Deterministic topological sort over a set of commits (parents before children),
/// tie-broken lexicographically by hex OID and guaranteed cycle-safe.
fn topo_sort_commits(raw_commits: &HashMap<Oid, Commit>) -> Vec<Oid> {
    let mut indegree: HashMap<Oid, usize> = HashMap::with_capacity(raw_commits.len());
    let mut kids: HashMap<Oid, Vec<Oid>> = HashMap::with_capacity(raw_commits.len());

    for (&oid, c) in raw_commits {
        let mut seen_parents: HashSet<Oid> = HashSet::with_capacity(c.parents.len());
        let mut valid_parents = 0usize;
        for &p in &c.parents {
            if p != oid && raw_commits.contains_key(&p) && seen_parents.insert(p) {
                valid_parents += 1;
                kids.entry(p).or_default().push(oid);
            }
        }
        indegree.insert(oid, valid_parents);
    }

    let mut ready: BTreeSet<String> = BTreeSet::new();
    let mut remaining: BTreeSet<String> = BTreeSet::new();
    let mut hex_to_oid: HashMap<String, Oid> = HashMap::with_capacity(raw_commits.len());
    for (&oid, &deg) in &indegree {
        let hex = oid.to_hex();
        hex_to_oid.insert(hex.clone(), oid);
        remaining.insert(hex.clone());
        if deg == 0 {
            ready.insert(hex);
        }
    }

    let mut topo: Vec<Oid> = Vec::with_capacity(raw_commits.len());
    while !remaining.is_empty() {
        let next_hex = if let Some(hex) = ready.pop_first() {
            remaining.remove(&hex);
            hex
        } else if let Some(hex) = remaining.pop_first() {
            // Corrupt cycle fallback: break deterministically by smallest remaining hex OID.
            hex
        } else {
            break;
        };

        let Some(&oid) = hex_to_oid.get(&next_hex) else {
            continue;
        };
        topo.push(oid);

        if let Some(children) = kids.get(&oid) {
            for &child in children {
                let child_hex = child.to_hex();
                if !remaining.contains(&child_hex) {
                    continue;
                }
                if let Some(d) = indegree.get_mut(&child) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        ready.insert(child_hex);
                    }
                }
            }
        }
    }

    topo
}

fn resolve_parent_tree(
    repo: &Repository,
    commits_cache: &HashMap<Oid, Commit>,
    oid_to_idx: &HashMap<String, u32>,
    nodes: &[DagNode],
    parent_oid: &Oid,
) -> Option<Oid> {
    if let Some(pc) = commits_cache.get(parent_oid) {
        return Some(pc.tree);
    }
    if let Some(tree_oid) = oid_to_idx
        .get(&parent_oid.to_hex())
        .and_then(|&pidx| nodes.get(pidx as usize))
        .filter(|pnode| !pnode.tree_oid.is_empty())
        .and_then(|pnode| Oid::from_hex(&pnode.tree_oid).ok())
    {
        return Some(tree_oid);
    }
    let raw = repo.get_object(parent_oid).ok()?;
    if raw.kind != ObjectKind::Commit {
        return None;
    }
    Commit::decode(&raw.payload).ok().map(|pc| pc.tree)
}

const MAX_TREE_DIFF_DEPTH: usize = 512;

struct TreeBloomCtx<'a> {
    repo: &'a Repository,
    oid_kind: OidKind,
    active: HashSet<(Option<Oid>, Option<Oid>)>,
    bloom: PathBloom,
}

fn compute_changed_paths_bloom<F>(
    repo: &Repository,
    oid_kind: OidKind,
    parents: &[Oid],
    resolve_tree: F,
    commit_tree: Oid,
) -> PathBloom
where
    F: Fn(&Oid) -> Option<Oid>,
{
    let mut ctx = TreeBloomCtx {
        repo,
        oid_kind,
        active: HashSet::new(),
        bloom: PathBloom::default(),
    };

    if parents.is_empty() {
        let _ = diff_tree_paths_into_bloom(&mut ctx, "", None, Some(commit_tree), 0);
        return ctx.bloom;
    }

    let mut seen_parent_trees: Vec<Oid> = Vec::with_capacity(parents.len());
    let mut first_parent_missing = false;
    for (idx, p) in parents.iter().enumerate() {
        match resolve_tree(p) {
            Some(ptree) if !seen_parent_trees.contains(&ptree) => {
                seen_parent_trees.push(ptree);
            }
            Some(_) => {}
            None if idx == 0 => {
                first_parent_missing = true;
            }
            None => {}
        }
    }

    if seen_parent_trees.is_empty() || first_parent_missing {
        let _ = diff_tree_paths_into_bloom(&mut ctx, "", None, Some(commit_tree), 0);
    }

    for ptree in seen_parent_trees {
        let _ = diff_tree_paths_into_bloom(&mut ctx, "", Some(ptree), Some(commit_tree), 0);
    }

    ctx.bloom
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
    ctx: &mut TreeBloomCtx<'_>,
    prefix: &str,
    a: Option<Oid>,
    b: Option<Oid>,
    depth: usize,
) -> Result<(), KineticError> {
    if a == b {
        return Ok(());
    }
    if depth >= MAX_TREE_DIFF_DEPTH || !ctx.active.insert((a, b)) {
        if !prefix.is_empty() {
            ctx.bloom.insert_path(prefix);
        }
        return Ok(());
    }

    let map_a = load_tree_entries(ctx.repo, ctx.oid_kind, a);
    let map_b = load_tree_entries(ctx.repo, ctx.oid_kind, b);
    let mut names: BTreeSet<String> = map_a.keys().cloned().collect();
    names.extend(map_b.keys().cloned());

    let mut result = Ok(());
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
        let step = match (va, vb) {
            (Some((ma, oa)), Some((mb, ob))) if ma.is_tree() && mb.is_tree() => {
                diff_tree_paths_into_bloom(ctx, &full, Some(oa), Some(ob), depth + 1)
            }
            (Some((ma, oa)), Some((mb, _ob))) if ma.is_tree() && !mb.is_tree() => {
                ctx.bloom.insert_path(&full);
                diff_tree_paths_into_bloom(ctx, &full, Some(oa), None, depth + 1)
            }
            (Some((ma, _oa)), Some((mb, ob))) if !ma.is_tree() && mb.is_tree() => {
                ctx.bloom.insert_path(&full);
                diff_tree_paths_into_bloom(ctx, &full, None, Some(ob), depth + 1)
            }
            (None, Some((mb, ob))) if mb.is_tree() => {
                ctx.bloom.insert_path(&full);
                diff_tree_paths_into_bloom(ctx, &full, None, Some(ob), depth + 1)
            }
            (Some((ma, oa)), None) if ma.is_tree() => {
                ctx.bloom.insert_path(&full);
                diff_tree_paths_into_bloom(ctx, &full, Some(oa), None, depth + 1)
            }
            _ => {
                ctx.bloom.insert_path(&full);
                Ok(())
            }
        };
        if let Err(err) = step {
            result = Err(err);
            break;
        }
    }

    ctx.active.remove(&(a, b));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_hash::ObjectFormat;
    use arks_object::{RawObject, Signature, TreeEntry, TreeMode};
    use arks_store::ObjectStore;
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

        // 3. Corrupt truncated JSON -> `load` fails closed, `load_or_rebuild` rebuilds cleanly.
        let index_path = dag_dir(&common).join("index.json");
        fs::write(
            &index_path,
            b"{\"version\":1,\"nodes\":[{\"oid\":\"truncated",
        )
        .unwrap();
        assert!(KineticDag::load(&common).is_err());
        let healed_json = KineticDag::load_or_rebuild(&common, &repo, &[c3]).unwrap();
        assert_eq!(healed_json.len(), 3);
        assert!(healed_json.is_ancestor(&c1.to_hex(), &c3.to_hex()));
        healed_json.verify_integrity().unwrap();

        // 4. Valid JSON with tampered Euler interval -> fails `verify_integrity`, auto-heals.
        let mut tampered = healed_json.clone();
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
}
