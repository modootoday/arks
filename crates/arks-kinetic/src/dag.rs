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

use crate::atomic::{remove_file_if_exists, write_atomic_nosync};
use crate::error::KineticError;
use crate::format::{dag_dir, ensure_kinetic_layout};
use arks_object::{Commit, ObjectKind, Tree};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::Arc;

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

    /// Binary format magic header (`ARKSDAG2`).
    pub const BINARY_MAGIC: &'static [u8; 8] = b"ARKSDAG2";

    /// Current binary `index.bin` schema version.
    pub const BINARY_FORMAT_VERSION: u32 = 2;

    /// Encode this `KineticDag` into the versioned `ARKSDAG2` binary format with a sorted
    /// binary-search OID lookup table and a trailing 32-byte SHA-256 integrity checksum.
    pub fn to_binary(&self) -> Result<Vec<u8>, KineticError> {
        let node_count_u32 = u32::try_from(self.nodes.len()).map_err(|_| {
            KineticError::InvalidFormat("K-DAG node count exceeds u32 capacity".to_string())
        })?;

        let oid_kind = match self.nodes.first() {
            Some(first) => Oid::from_hex(&first.oid)
                .map_err(|err| {
                    KineticError::InvalidFormat(format!(
                        "K-DAG node 0 has non-OID hex `{}`: {err}",
                        first.oid
                    ))
                })?
                .kind(),
            None => OidKind::Sha1,
        };
        let oid_len = oid_kind.digest_len();
        let oid_len_u8 = u8::try_from(oid_len).map_err(|_| {
            KineticError::InvalidFormat(format!("unsupported K-DAG OID length {oid_len}"))
        })?;

        let mut commit_oids: Vec<Oid> = Vec::with_capacity(self.nodes.len());
        let mut tree_oids: Vec<Option<Oid>> = Vec::with_capacity(self.nodes.len());
        let mut total_parents_usize: usize = 0;

        for (i, node) in self.nodes.iter().enumerate() {
            let oid = Oid::from_hex(&node.oid).map_err(|err| {
                KineticError::InvalidFormat(format!(
                    "K-DAG node {i} has invalid commit OID `{}`: {err}",
                    node.oid
                ))
            })?;
            if oid.kind() != oid_kind {
                return Err(KineticError::InvalidFormat(format!(
                    "K-DAG node {i} OID width mismatch: expected {oid_len} bytes, got {}",
                    oid.kind().digest_len()
                )));
            }
            let tree_oid = if node.tree_oid.is_empty() {
                None
            } else {
                let toid = Oid::from_hex(&node.tree_oid).map_err(|err| {
                    KineticError::InvalidFormat(format!(
                        "K-DAG node {i} has invalid tree OID `{}`: {err}",
                        node.tree_oid
                    ))
                })?;
                if toid.kind() != oid_kind {
                    return Err(KineticError::InvalidFormat(format!(
                        "K-DAG node {i} tree OID width mismatch: expected {oid_len} bytes, got {}",
                        toid.kind().digest_len()
                    )));
                }
                Some(toid)
            };
            for &p_idx in &node.parents {
                if p_idx >= node_count_u32 {
                    return Err(KineticError::InvalidFormat(format!(
                        "K-DAG node {i} references out-of-bounds parent index {p_idx} (len={node_count_u32})"
                    )));
                }
            }
            total_parents_usize = total_parents_usize
                .checked_add(node.parents.len())
                .ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG total parent count overflow".to_string())
                })?;
            commit_oids.push(oid);
            tree_oids.push(tree_oid);
        }

        let total_parents_u32 = u32::try_from(total_parents_usize).map_err(|_| {
            KineticError::InvalidFormat("K-DAG total parent count exceeds u32 capacity".to_string())
        })?;

        let mut sorted_lookup: Vec<(&[u8], u32)> = commit_oids
            .iter()
            .enumerate()
            .map(|(i, oid)| (oid.as_bytes(), i as u32))
            .collect();
        sorted_lookup.sort_unstable_by(|a, b| a.0.cmp(b.0));
        for pair in sorted_lookup.windows(2) {
            if let [a, b] = pair
                && a.0 == b.0
            {
                return Err(KineticError::InvalidFormat(format!(
                    "duplicate commit OID at K-DAG nodes {} and {}",
                    a.1, b.1
                )));
            }
        }

        let mut bloom_pool: Vec<u8> = Vec::new();
        let mut bloom_meta: Vec<(u32, u16)> = Vec::with_capacity(self.nodes.len());
        for node in &self.nodes {
            if node.changed_paths.lo == 0 && node.changed_paths.hi == 0 {
                let off = u32::try_from(bloom_pool.len()).map_err(|_| {
                    KineticError::InvalidFormat("K-DAG bloom pool exceeds u32 capacity".to_string())
                })?;
                bloom_meta.push((off, 0));
            } else {
                let off = u32::try_from(bloom_pool.len()).map_err(|_| {
                    KineticError::InvalidFormat("K-DAG bloom pool exceeds u32 capacity".to_string())
                })?;
                bloom_pool.extend_from_slice(&node.changed_paths.lo.to_le_bytes());
                bloom_pool.extend_from_slice(&node.changed_paths.hi.to_le_bytes());
                bloom_meta.push((off, 16));
            }
        }
        let bloom_pool_len_u32 = u32::try_from(bloom_pool.len()).map_err(|_| {
            KineticError::InvalidFormat("K-DAG bloom pool exceeds u32 capacity".to_string())
        })?;

        let n = self.nodes.len();
        let total_size = BINARY_HEADER_LEN
            .checked_add(n.checked_mul(oid_len).ok_or_else(|| {
                KineticError::InvalidFormat("K-DAG binary size overflow".to_string())
            })?)
            .and_then(|v| v.checked_add(n.checked_mul(oid_len + 4)?))
            .and_then(|v| v.checked_add(n.checked_mul(oid_len)?))
            .and_then(|v| v.checked_add(n.checked_mul(NODE_RECORD_LEN)?))
            .and_then(|v| v.checked_add(total_parents_usize.checked_mul(4)?))
            .and_then(|v| v.checked_add(bloom_pool.len()))
            .and_then(|v| v.checked_add(CHECKSUM_LEN))
            .ok_or_else(|| KineticError::InvalidFormat("K-DAG binary size overflow".to_string()))?;

        let mut buf = Vec::with_capacity(total_size);

        // 1. Header (28 bytes).
        buf.extend_from_slice(Self::BINARY_MAGIC);
        buf.extend_from_slice(&Self::BINARY_FORMAT_VERSION.to_le_bytes());
        buf.push(oid_len_u8);
        buf.extend_from_slice(&[0u8; 3]);
        buf.extend_from_slice(&node_count_u32.to_le_bytes());
        buf.extend_from_slice(&total_parents_u32.to_le_bytes());
        buf.extend_from_slice(&bloom_pool_len_u32.to_le_bytes());

        // 2. Fixed-width Commit OID table.
        for oid in &commit_oids {
            buf.extend_from_slice(oid.as_bytes());
        }

        // 3. Sorted `(oid_bytes, node_idx: u32)` lookup index table.
        for (oid_bytes, idx) in sorted_lookup {
            buf.extend_from_slice(oid_bytes);
            buf.extend_from_slice(&idx.to_le_bytes());
        }

        // 4. Fixed-width Tree OID table.
        let zero_oid = [0u8; 32];
        for opt_tree in &tree_oids {
            match opt_tree {
                Some(toid) => buf.extend_from_slice(toid.as_bytes()),
                None => buf.extend_from_slice(&zero_oid[..oid_len]),
            }
        }

        // 5. Fixed-width Node Records (28 bytes each).
        let mut parent_cursor: u32 = 0;
        for (i, node) in self.nodes.iter().enumerate() {
            let parent_len = u32::try_from(node.parents.len()).map_err(|_| {
                KineticError::InvalidFormat("K-DAG node parent count exceeds u32".to_string())
            })?;
            let mut flags = 0u8;
            if node.has_merge_ancestor {
                flags |= NODE_FLAG_HAS_MERGE_ANCESTOR;
            }
            if tree_oids.get(i).is_some_and(Option::is_some) {
                flags |= NODE_FLAG_HAS_TREE_OID;
            }
            let (bloom_off, bloom_len) = bloom_meta.get(i).copied().unwrap_or((0, 0));

            buf.extend_from_slice(&parent_cursor.to_le_bytes());
            buf.extend_from_slice(&parent_len.to_le_bytes());
            buf.extend_from_slice(&node.generation.to_le_bytes());
            buf.extend_from_slice(&node.entry.to_le_bytes());
            buf.extend_from_slice(&node.exit.to_le_bytes());
            buf.push(flags);
            buf.push(0u8);
            buf.extend_from_slice(&bloom_len.to_le_bytes());
            buf.extend_from_slice(&bloom_off.to_le_bytes());

            parent_cursor = parent_cursor.checked_add(parent_len).ok_or_else(|| {
                KineticError::InvalidFormat("K-DAG parent offset overflow".to_string())
            })?;
        }

        // 6. Flat Parent Index array.
        for node in &self.nodes {
            for &p_idx in &node.parents {
                buf.extend_from_slice(&p_idx.to_le_bytes());
            }
        }

        // 7. Variable-length Path Bloom segment pool.
        buf.extend_from_slice(&bloom_pool);

        // 8. Trailing 32-byte SHA-256 checksum over all preceding bytes.
        let digest = Sha256::digest(&buf);
        buf.extend_from_slice(&digest);

        Ok(buf)
    }

    /// Decode and validate a `KineticDag` from the versioned `ARKSDAG2` binary format,
    /// verifying magic, header bounds, table integrity, and the trailing SHA-256 checksum
    /// fail-closed while preserving persisted Euler intervals for [`Self::verify_integrity`].
    pub fn from_binary(bytes: &[u8]) -> Result<Self, KineticError> {
        let layout = parse_and_validate_binary(bytes)?;
        let mut nodes = Vec::with_capacity(layout.node_count);

        for i in 0..layout.node_count {
            let oid_off = layout.oid_table_off + i * layout.oid_len;
            let oid_slice = bytes
                .get(oid_off..oid_off + layout.oid_len)
                .ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG commit OID slice out of bounds".to_string())
                })?;
            let oid_hex = Oid::from_bytes(layout.oid_kind, oid_slice)?.to_hex();

            let rec = read_raw_node_record(bytes, layout.records_off + i * NODE_RECORD_LEN)
                .ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG node record out of bounds".to_string())
                })?;

            let tree_oid = if (rec.flags & NODE_FLAG_HAS_TREE_OID) != 0 {
                let tree_off = layout.tree_table_off + i * layout.oid_len;
                let tree_slice =
                    bytes
                        .get(tree_off..tree_off + layout.oid_len)
                        .ok_or_else(|| {
                            KineticError::InvalidFormat(
                                "K-DAG tree OID slice out of bounds".to_string(),
                            )
                        })?;
                Oid::from_bytes(layout.oid_kind, tree_slice)?.to_hex()
            } else {
                String::new()
            };

            let mut parents = Vec::with_capacity(rec.parent_len as usize);
            let p_start = rec.parent_off as usize;
            let p_end = p_start + rec.parent_len as usize;
            for p_slot in p_start..p_end {
                let p_idx =
                    read_u32_le(bytes, layout.parents_off + p_slot * 4).ok_or_else(|| {
                        KineticError::InvalidFormat("K-DAG parent index out of bounds".to_string())
                    })?;
                parents.push(p_idx);
            }

            let changed_paths = if rec.bloom_len == 0 {
                PathBloom::default()
            } else {
                let b_off = layout.bloom_pool_off + rec.bloom_off as usize;
                let lo = read_u64_le(bytes, b_off).ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG bloom lo out of bounds".to_string())
                })?;
                let hi = read_u64_le(bytes, b_off + 8).ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG bloom hi out of bounds".to_string())
                })?;
                PathBloom { lo, hi }
            };

            nodes.push(DagNode {
                oid: oid_hex,
                tree_oid,
                parents,
                generation: rec.generation,
                entry: rec.entry,
                exit: rec.exit,
                has_merge_ancestor: (rec.flags & NODE_FLAG_HAS_MERGE_ANCESTOR) != 0,
                changed_paths,
            });
        }

        let mut dag = Self {
            version: Self::FORMAT_VERSION,
            nodes,
            oid_to_idx: HashMap::new(),
            children_map: Vec::new(),
            fp_prev_merge: Vec::new(),
        };
        dag.rebuild_lookup_tables();
        Ok(dag)
    }

    /// Persist the `K-DAG` binary index atomically under `.git/arks/kinetic/dag/index.bin`
    /// without `fsync` (reconstructible cache) and remove any stale legacy `index.json`.
    pub fn save(&self, common_dir: &Path) -> Result<(), KineticError> {
        ensure_kinetic_layout(common_dir)?;
        let ddir = dag_dir(common_dir);
        let bytes = self.to_binary()?;
        write_atomic_nosync(&ddir.join("index.bin"), &bytes)?;
        let legacy_json = ddir.join("index.json");
        if legacy_json.is_file() {
            let _ = remove_file_if_exists(&legacy_json);
        }
        Ok(())
    }

    /// Load persisted `K-DAG` index if present (`index.bin` preferred, falling back to legacy
    /// `index.json`), repopulating transient lookup tables without overwriting persisted Euler
    /// intervals so [`Self::verify_integrity`] can inspect them.
    pub fn load(common_dir: &Path) -> Result<Option<Self>, KineticError> {
        let ddir = dag_dir(common_dir);
        let bin_path = ddir.join("index.bin");
        if bin_path.exists() {
            let bytes = fs::read(&bin_path)?;
            return Self::from_binary(&bytes).map(Some);
        }
        let json_path = ddir.join("index.json");
        if json_path.exists() {
            let bytes = fs::read(&json_path)?;
            let mut dag: Self = serde_json::from_slice(&bytes)?;
            dag.rebuild_lookup_tables();
            return Ok(Some(dag));
        }
        Ok(None)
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

const BINARY_HEADER_LEN: usize = 28;
const NODE_RECORD_LEN: usize = 28;
const CHECKSUM_LEN: usize = 32;
const NODE_FLAG_HAS_MERGE_ANCESTOR: u8 = 0x01;
const NODE_FLAG_HAS_TREE_OID: u8 = 0x02;
const KNOWN_NODE_FLAGS_MASK: u8 = NODE_FLAG_HAS_MERGE_ANCESTOR | NODE_FLAG_HAS_TREE_OID;

#[derive(Debug, Clone, Copy)]
struct BinaryDagLayout {
    oid_kind: OidKind,
    oid_len: usize,
    node_count: usize,
    oid_table_off: usize,
    lookup_table_off: usize,
    tree_table_off: usize,
    records_off: usize,
    parents_off: usize,
    bloom_pool_off: usize,
}

#[derive(Debug, Clone, Copy)]
struct RawNodeRecord {
    parent_off: u32,
    parent_len: u32,
    generation: u32,
    entry: u32,
    exit: u32,
    flags: u8,
    pad: u8,
    bloom_len: u16,
    bloom_off: u32,
}

impl RawNodeRecord {
    #[inline]
    fn has_merge_ancestor(&self) -> bool {
        (self.flags & NODE_FLAG_HAS_MERGE_ANCESTOR) != 0
    }
}

#[inline]
fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    let arr: [u8; 2] = slice.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> Option<u64> {
    let slice = bytes.get(off..off.checked_add(8)?)?;
    let arr: [u8; 8] = slice.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

#[inline]
fn read_raw_node_record(bytes: &[u8], off: usize) -> Option<RawNodeRecord> {
    let parent_off = read_u32_le(bytes, off)?;
    let parent_len = read_u32_le(bytes, off + 4)?;
    let generation = read_u32_le(bytes, off + 8)?;
    let entry = read_u32_le(bytes, off + 12)?;
    let exit = read_u32_le(bytes, off + 16)?;
    let flags = *bytes.get(off + 20)?;
    let pad = *bytes.get(off + 21)?;
    let bloom_len = read_u16_le(bytes, off + 22)?;
    let bloom_off = read_u32_le(bytes, off + 24)?;
    Some(RawNodeRecord {
        parent_off,
        parent_len,
        generation,
        entry,
        exit,
        flags,
        pad,
        bloom_len,
        bloom_off,
    })
}

fn parse_and_validate_binary(bytes: &[u8]) -> Result<BinaryDagLayout, KineticError> {
    if bytes.len() < BINARY_HEADER_LEN + CHECKSUM_LEN {
        return Err(KineticError::InvalidFormat(format!(
            "truncated K-DAG binary index: {} bytes (minimum {})",
            bytes.len(),
            BINARY_HEADER_LEN + CHECKSUM_LEN
        )));
    }
    if bytes.get(0..8) != Some(KineticDag::BINARY_MAGIC.as_slice()) {
        return Err(KineticError::InvalidFormat(
            "invalid K-DAG binary magic (expected ARKSDAG2)".to_string(),
        ));
    }

    let payload_len = bytes.len() - CHECKSUM_LEN;
    let payload = bytes.get(..payload_len).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG payload slice out of bounds".to_string())
    })?;
    let stored_checksum = bytes.get(payload_len..).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG checksum slice out of bounds".to_string())
    })?;
    let computed_checksum = Sha256::digest(payload);
    if stored_checksum != computed_checksum.as_slice() {
        return Err(KineticError::InvalidFormat(
            "K-DAG binary index SHA-256 checksum mismatch".to_string(),
        ));
    }

    let version = read_u32_le(bytes, 8).ok_or_else(|| {
        KineticError::InvalidFormat("missing K-DAG binary header version".to_string())
    })?;
    if version != KineticDag::BINARY_FORMAT_VERSION {
        return Err(KineticError::InvalidFormat(format!(
            "unsupported K-DAG binary version {version} (expected {})",
            KineticDag::BINARY_FORMAT_VERSION
        )));
    }

    let oid_len_u8 = *bytes
        .get(12)
        .ok_or_else(|| KineticError::InvalidFormat("missing K-DAG header oid_len".to_string()))?;
    let oid_kind = match oid_len_u8 {
        20 => OidKind::Sha1,
        32 => OidKind::Sha256,
        other => {
            return Err(KineticError::InvalidFormat(format!(
                "unsupported K-DAG OID byte length {other} (expected 20 or 32)"
            )));
        }
    };
    let oid_len = oid_kind.digest_len();

    if bytes.get(13..16) != Some([0u8, 0u8, 0u8].as_slice()) {
        return Err(KineticError::InvalidFormat(
            "non-zero reserved header bytes in K-DAG binary index".to_string(),
        ));
    }

    let node_count_u32 = read_u32_le(bytes, 16)
        .ok_or_else(|| KineticError::InvalidFormat("missing K-DAG node_count".to_string()))?;
    let total_parents_u32 = read_u32_le(bytes, 20)
        .ok_or_else(|| KineticError::InvalidFormat("missing K-DAG total_parents".to_string()))?;
    let bloom_pool_len_u32 = read_u32_le(bytes, 24)
        .ok_or_else(|| KineticError::InvalidFormat("missing K-DAG bloom_pool_len".to_string()))?;

    let node_count = node_count_u32 as usize;
    let total_parents = total_parents_u32 as usize;
    let bloom_pool_len = bloom_pool_len_u32 as usize;

    let oid_table_off = BINARY_HEADER_LEN;
    let oid_table_len = node_count
        .checked_mul(oid_len)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG OID table size overflow".to_string()))?;
    let lookup_table_off = oid_table_off.checked_add(oid_table_len).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG lookup table offset overflow".to_string())
    })?;
    let lookup_stride = oid_len + 4;
    let lookup_table_len = node_count.checked_mul(lookup_stride).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG lookup table size overflow".to_string())
    })?;
    let tree_table_off = lookup_table_off
        .checked_add(lookup_table_len)
        .ok_or_else(|| {
            KineticError::InvalidFormat("K-DAG tree table offset overflow".to_string())
        })?;
    let records_off = tree_table_off
        .checked_add(oid_table_len)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG records offset overflow".to_string()))?;
    let records_len = node_count
        .checked_mul(NODE_RECORD_LEN)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG records size overflow".to_string()))?;
    let parents_off = records_off
        .checked_add(records_len)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG parents offset overflow".to_string()))?;
    let parents_len = total_parents
        .checked_mul(4)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG parents size overflow".to_string()))?;
    let bloom_pool_off = parents_off.checked_add(parents_len).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG bloom pool offset overflow".to_string())
    })?;
    let expected_payload_len = bloom_pool_off.checked_add(bloom_pool_len).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG total payload size overflow".to_string())
    })?;

    if expected_payload_len != payload_len {
        return Err(KineticError::InvalidFormat(format!(
            "K-DAG binary length mismatch: expected {} bytes, found {}",
            expected_payload_len.saturating_add(CHECKSUM_LEN),
            bytes.len()
        )));
    }

    // Validate all fixed-width node record bounds and flag bits.
    for i in 0..node_count {
        let rec =
            read_raw_node_record(bytes, records_off + i * NODE_RECORD_LEN).ok_or_else(|| {
                KineticError::InvalidFormat(format!("K-DAG node record {i} out of bounds"))
            })?;
        if (rec.flags & !KNOWN_NODE_FLAGS_MASK) != 0 || rec.pad != 0 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG node record {i} has unknown flags/padding (flags=0x{:02x}, pad=0x{:02x})",
                rec.flags, rec.pad
            )));
        }
        let parent_end = rec.parent_off.checked_add(rec.parent_len).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG node {i} parent slice overflow"))
        })?;
        if parent_end > total_parents_u32 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG node {i} parent slice [{}, {}) exceeds total_parents {total_parents_u32}",
                rec.parent_off, parent_end
            )));
        }
        if rec.bloom_len != 0 && rec.bloom_len < 16 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG node {i} has invalid bloom_len {} (expected 0 or >= 16)",
                rec.bloom_len
            )));
        }
        let bloom_end = rec
            .bloom_off
            .checked_add(u32::from(rec.bloom_len))
            .ok_or_else(|| {
                KineticError::InvalidFormat(format!("K-DAG node {i} bloom slice overflow"))
            })?;
        if bloom_end > bloom_pool_len_u32 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG node {i} bloom slice [{}, {}) exceeds bloom_pool_len {bloom_pool_len_u32}",
                rec.bloom_off, bloom_end
            )));
        }
    }

    // Validate all parent indices reference in-bounds nodes.
    for p_slot in 0..total_parents {
        let p_idx = read_u32_le(bytes, parents_off + p_slot * 4).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG parent slot {p_slot} out of bounds"))
        })?;
        if p_idx >= node_count_u32 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG parent slot {p_slot} references out-of-bounds node {p_idx} (node_count={node_count_u32})"
            )));
        }
    }

    // Validate sorted lookup table: strictly increasing OIDs, valid node_idx, exact OID binding.
    let mut prev_oid: Option<&[u8]> = None;
    for j in 0..node_count {
        let entry_off = lookup_table_off + j * lookup_stride;
        let lookup_oid = bytes.get(entry_off..entry_off + oid_len).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG lookup entry {j} out of bounds"))
        })?;
        let node_idx = read_u32_le(bytes, entry_off + oid_len).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG lookup index {j} out of bounds"))
        })?;
        if node_idx >= node_count_u32 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG lookup entry {j} references out-of-bounds node_idx {node_idx}"
            )));
        }
        let table_off = oid_table_off + (node_idx as usize) * oid_len;
        let table_oid = bytes.get(table_off..table_off + oid_len).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG OID table entry {node_idx} out of bounds"))
        })?;
        if lookup_oid != table_oid {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG lookup entry {j} OID does not match OID table entry {node_idx}"
            )));
        }
        if let Some(prev) = prev_oid
            && prev >= lookup_oid
        {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG lookup table is not strictly sorted at entry {j}"
            )));
        }
        prev_oid = Some(lookup_oid);
    }

    Ok(BinaryDagLayout {
        oid_kind,
        oid_len,
        node_count,
        oid_table_off,
        lookup_table_off,
        tree_table_off,
        records_off,
        parents_off,
        bloom_pool_off,
    })
}

/// Safe bounded-slice zero-copy view over a binary `ARKSDAG2` `K-DAG` index buffer.
///
/// Backed by `Arc<[u8]>` with `#![forbid(unsafe_code)]`: performs `O(log N)` binary-search
/// OID lookup, O(1) generation/Euler-interval ancestry checks, and changed-path Bloom probes
/// directly against the validated binary buffer without constructing per-node heap objects
/// or a `HashMap`.
#[derive(Debug, Clone)]
pub struct KineticDagView {
    data: Arc<[u8]>,
    oid_kind: OidKind,
    oid_len: usize,
    node_count: usize,
    lookup_table_off: usize,
    records_off: usize,
    parents_off: usize,
    bloom_pool_off: usize,
}

impl KineticDagView {
    /// Open and validate `.git/arks/kinetic/dag/index.bin` as a zero-copy view if present.
    pub fn open(common_dir: &Path) -> Result<Option<Self>, KineticError> {
        let path = dag_dir(common_dir).join("index.bin");
        match fs::read(&path) {
            Ok(bytes) => Self::from_bytes(Arc::from(bytes)).map(Some),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Construct a validated zero-copy view over an in-memory `ARKSDAG2` byte buffer,
    /// verifying header bounds, table invariants, and trailing SHA-256 checksum fail-closed.
    pub fn from_bytes(bytes: Arc<[u8]>) -> Result<Self, KineticError> {
        let layout = parse_and_validate_binary(&bytes)?;
        Ok(Self {
            data: bytes,
            oid_kind: layout.oid_kind,
            oid_len: layout.oid_len,
            node_count: layout.node_count,
            lookup_table_off: layout.lookup_table_off,
            records_off: layout.records_off,
            parents_off: layout.parents_off,
            bloom_pool_off: layout.bloom_pool_off,
        })
    }

    /// Total number of indexed commit nodes in this view.
    pub fn node_count(&self) -> usize {
        self.node_count
    }

    /// OID width (`Sha1` or `Sha256`) of this binary index.
    pub fn oid_kind(&self) -> OidKind {
        self.oid_kind
    }

    /// Look up the dense node index for `oid` in `O(log N)` directly against the sorted
    /// binary lookup table without allocating a `HashMap`.
    pub fn lookup_idx(&self, oid: &Oid) -> Option<u32> {
        if oid.kind() != self.oid_kind {
            return None;
        }
        let target = oid.as_bytes();
        if target.len() != self.oid_len {
            return None;
        }
        let stride = self.oid_len + 4;
        let mut lo = 0usize;
        let mut hi = self.node_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry_off = self.lookup_table_off + mid * stride;
            let mid_oid = self.data.get(entry_off..entry_off + self.oid_len)?;
            match mid_oid.cmp(target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    return read_u32_le(&self.data, entry_off + self.oid_len);
                }
            }
        }
        None
    }

    /// Read the topological generation number for node `idx`, or `None` if out of bounds.
    pub fn generation(&self, idx: u32) -> Option<u32> {
        self.raw_record(idx).map(|rec| rec.generation)
    }

    /// Amortized O(1) ancestry test directly on the zero-copy binary buffer: true iff
    /// `ancestor` is equal to or an ancestor of `descendant` in this index.
    pub fn is_ancestor(&self, ancestor: &Oid, descendant: &Oid) -> bool {
        let (Some(a_idx), Some(d_idx)) = (self.lookup_idx(ancestor), self.lookup_idx(descendant))
        else {
            return false;
        };
        if a_idx == d_idx {
            return true;
        }
        let (Some(a_rec), Some(d_rec)) = (self.raw_record(a_idx), self.raw_record(d_idx)) else {
            return false;
        };

        // 1. O(1) generation pruning.
        if a_rec.generation >= d_rec.generation {
            return false;
        }
        // 2. O(1) first-parent spanning-tree Euler interval hit.
        if raw_interval_contains(&a_rec, &d_rec) {
            return true;
        }
        // 3. O(1) merge-free negative pruning.
        if !d_rec.has_merge_ancestor() {
            return false;
        }

        // 4. Generation-pruned traversal through merge-bearing ancestors only.
        let min_gen = a_rec.generation;
        let mut visited: HashSet<u32> = HashSet::new();
        let mut stack: Vec<u32> = vec![d_idx];
        visited.insert(d_idx);

        while let Some(u) = stack.pop() {
            let Some(unode) = self.raw_record(u) else {
                continue;
            };
            if raw_interval_contains(&a_rec, &unode) {
                return true;
            }
            let p_start = unode.parent_off as usize;
            let p_end = p_start.saturating_add(unode.parent_len as usize);
            for p_slot in p_start..p_end {
                let Some(p_idx) = read_u32_le(&self.data, self.parents_off + p_slot * 4) else {
                    continue;
                };
                if p_idx == a_idx {
                    return true;
                }
                let Some(pnode) = self.raw_record(p_idx) else {
                    continue;
                };
                if pnode.generation < min_gen {
                    continue;
                }
                if raw_interval_contains(&a_rec, &pnode) {
                    return true;
                }
                if pnode.has_merge_ancestor() && visited.insert(p_idx) {
                    stack.push(p_idx);
                }
            }
        }
        false
    }

    /// Return `true` if `oid` is indexed and its Changed-Path Bloom filter indicates `path`
    /// may have been modified in this commit (zero false negatives).
    pub fn may_touch_path(&self, oid: &Oid, path: &str) -> bool {
        let Some(idx) = self.lookup_idx(oid) else {
            return false;
        };
        let Some(rec) = self.raw_record(idx) else {
            return false;
        };
        if rec.bloom_len == 0 {
            return false;
        }
        let b_start = self.bloom_pool_off.saturating_add(rec.bloom_off as usize);
        let b_len = usize::from(rec.bloom_len);
        let Some(bloom_slice) = self.data.get(b_start..b_start.saturating_add(b_len)) else {
            return false;
        };
        if bloom_slice.len() == 16 {
            let (Some(lo), Some(hi)) = (read_u64_le(bloom_slice, 0), read_u64_le(bloom_slice, 8))
            else {
                return false;
            };
            return PathBloom { lo, hi }.may_contain(path);
        }
        if bloom_slice.iter().all(|&b| b == 0) {
            return false;
        }
        let n_bits = (bloom_slice.len() as u64).saturating_mul(8);
        if n_bits == 0 {
            return false;
        }
        let (h1, h2) = fnv1a_pair(path.as_bytes());
        for k in 0..4u64 {
            let bit = h1.wrapping_add(k.wrapping_mul(h2)) % n_bits;
            let byte_idx = (bit / 8) as usize;
            let mask = 1u8 << (bit % 8);
            if bloom_slice.get(byte_idx).copied().unwrap_or(0) & mask == 0 {
                return false;
            }
        }
        true
    }

    #[inline]
    fn raw_record(&self, idx: u32) -> Option<RawNodeRecord> {
        let idx_usize = idx as usize;
        if idx_usize >= self.node_count {
            return None;
        }
        read_raw_node_record(&self.data, self.records_off + idx_usize * NODE_RECORD_LEN)
    }
}

#[inline]
fn raw_interval_contains(outer: &RawNodeRecord, inner: &RawNodeRecord) -> bool {
    outer.entry > 0
        && inner.entry > 0
        && outer.entry <= outer.exit
        && inner.entry <= inner.exit
        && outer.entry <= inner.entry
        && inner.exit <= outer.exit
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

        let mk_nested_tree =
            |repo: &mut Repository, dir_name: &str, file_name: &str, data: &[u8]| {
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
}
