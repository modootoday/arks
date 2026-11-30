//! `K-Merge`: Algebraic Signed-Multiset Conflict Lattice & Clean Git Materialization Projection.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3.3, §4.
//!
//! Mathematical model (clean-room derivation from free abelian group algebra):
//! Any tree or blob state is an odd-length alternating signed sum:
//!
//!   S = p_0 + sum_{i=1..k} (p_i - b_i)
//!
//! stored canonically as `(adds, removes)` with invariant `adds.len() == removes.len() + 1`.
//!
//! Key guarantees:
//! - Exact cancellation (`+X - X = 0`) eliminates nested recursive conflicts when
//!   rebasing conflicted revisions (`D + ((C + (B - A)) - C) == D + (B - A)`).
//! - Revert identity (`E + (C - E) == C`) restores clean state even when reverting a
//!   conflicted revision.
//! - Subtree laziness short-circuits recursion whenever a subtree expression simplifies
//!   to a single OID (`O(modified paths)`).
//! - Clean Git Materialization Projection NEVER emits `.jjconflict-*` dummy directories;
//!   every materialized tree is a 100% valid Git tree passing `git fsck --full --strict`.

use crate::error::KineticError;
use crate::resolvers::ResolverRegistry;
use arks_hash::ObjectFormat;
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// Policy governing identical edits on multiple positive sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SameChangePolicy {
    /// Default Git-friendly idempotent convergence: if all remaining positive sides
    /// after cancellation agree on a single value, collapse to that clean value.
    #[default]
    Accept,
    /// Strict lossless multiset algebra: retain multi-term expressions even when
    /// all positive sides agree.
    Strict,
}

/// Canonical odd-length signed multiset expression over state terms `T`.
///
/// Invariant: `adds.len() == removes.len() + 1` and `!adds.is_empty()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictExpr<T> {
    pub adds: Vec<T>,
    pub removes: Vec<T>,
}

impl<T: Clone + Eq> ConflictExpr<T> {
    /// Clean (non-conflicted) single-term state.
    pub fn resolved(value: T) -> Self {
        Self {
            adds: vec![value],
            removes: Vec::new(),
        }
    }

    /// Construct from explicit `adds` and `removes`, validating the odd-length invariant.
    pub fn new(adds: Vec<T>, removes: Vec<T>) -> Result<Self, KineticError> {
        if adds.len() != removes.len() + 1 {
            return Err(KineticError::InvalidConflict(format!(
                "adds.len() ({}) must equal removes.len() + 1 ({})",
                adds.len(),
                removes.len() + 1
            )));
        }
        Ok(Self { adds, removes })
    }

    /// Construct a standard 3-way merge expression: `ours + (theirs - base)`.
    pub fn three_way(base: T, ours: T, theirs: T) -> Self {
        Self {
            adds: vec![ours, theirs],
            removes: vec![base],
        }
    }

    /// Compose `side1 + (side2 - base)` over arbitrary (possibly already conflicted) expressions.
    ///
    /// Preserves invariant:
    /// `(a1 + a2 + r0) - (r1 + r2 + a0) = (a1-r1) + (a2-r2) - (a0-r0) = 1 + 1 - 1 = 1`.
    pub fn merge(base: &Self, side1: &Self, side2: &Self) -> Self {
        let mut adds = Vec::with_capacity(side1.adds.len() + side2.adds.len() + base.removes.len());
        adds.extend(side1.adds.iter().cloned());
        adds.extend(side2.adds.iter().cloned());
        adds.extend(base.removes.iter().cloned());

        let mut removes =
            Vec::with_capacity(side1.removes.len() + side2.removes.len() + base.adds.len());
        removes.extend(side1.removes.iter().cloned());
        removes.extend(side2.removes.iter().cloned());
        removes.extend(base.adds.iter().cloned());

        Self { adds, removes }
    }

    /// Apply a delta `(new_tip - old_tip)` onto `self`: `self + (new_tip - old_tip)`.
    pub fn apply_delta(&self, old_tip: &Self, new_tip: &Self) -> Self {
        Self::merge(old_tip, self, new_tip)
    }

    /// Flatten and normalize via exact `+X - X` cancellation and optional same-change collapse.
    pub fn simplify(&mut self, policy: SameChangePolicy) {
        let mut new_removes = Vec::with_capacity(self.removes.len());
        for rem in self.removes.drain(..) {
            if let Some(pos) = self.adds.iter().position(|a| *a == rem) {
                self.adds.remove(pos);
            } else {
                new_removes.push(rem);
            }
        }
        self.removes = new_removes;

        if policy == SameChangePolicy::Accept && self.adds.len() > 1 {
            let first = &self.adds[0];
            if self.adds.iter().all(|a| a == first) {
                let winner = first.clone();
                self.adds.clear();
                self.adds.push(winner);
                self.removes.clear();
            }
        }
    }

    /// Return a simplified copy without mutating `self`.
    pub fn simplified(&self, policy: SameChangePolicy) -> Self {
        let mut cloned = self.clone();
        cloned.simplify(policy);
        cloned
    }

    /// True when the expression has collapsed to a single clean state.
    pub fn is_resolved(&self) -> bool {
        self.removes.is_empty() && self.adds.len() == 1
    }

    /// Return the single clean value if resolved.
    pub fn as_resolved(&self) -> Option<&T> {
        if self.is_resolved() {
            self.adds.first()
        } else {
            None
        }
    }

    /// Map each term through `f` preserving expression structure.
    pub fn map<U: Clone + Eq>(&self, mut f: impl FnMut(&T) -> U) -> ConflictExpr<U> {
        ConflictExpr {
            adds: self.adds.iter().map(&mut f).collect(),
            removes: self.removes.iter().map(&mut f).collect(),
        }
    }
}

/// Serializable file/entry term inside a persisted `ConflictManifest`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EntryTerm {
    /// Git mode string (`100644`, `100755`, `120000`, `160000`, `40000`).
    pub mode: String,
    /// Hex OID string.
    pub oid: String,
}

impl EntryTerm {
    pub fn from_mode_oid(mode: TreeMode, oid: &Oid) -> Self {
        Self {
            mode: mode.as_str().to_string(),
            oid: oid.to_hex(),
        }
    }

    pub fn to_mode_oid(&self) -> Result<(TreeMode, Oid), KineticError> {
        let mode = TreeMode::parse(&self.mode)?;
        let oid = Oid::from_hex(&self.oid)?;
        Ok((mode, oid))
    }
}

/// Lossless algebraic conflict descriptor for a single repository path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathConflict {
    pub path: String,
    pub expr: ConflictExpr<Option<EntryTerm>>,
    /// Conflict class (`content`, `modify/delete`, `add/add`, `mode`, `file/dir`, `n-way`,
    /// `rename/modify`, `rename/delete`, `rename/rename(1->2)`, `rename/rename(2->1)`).
    pub kind: String,
}

/// Persisted manifest in `.git/arks/kinetic/conflicts/<sha256>.json`.
///
/// Retains the exact root tree expression PLUS per-path lossless algebraic
/// conflict expressions while the Canonical Git Plane holds a clean, `git fsck`-pure
/// materialized Git tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictManifest {
    /// Root tree algebraic expression (`None` represents an empty tree).
    pub root_tree_expr: ConflictExpr<Option<String>>,
    /// Per-path unresolved conflicts (sorted by path).
    pub paths: Vec<PathConflict>,
}

impl ConflictManifest {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

/// Deterministic file/symlink rename detected during a 3-way algebraic tree merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedRename {
    /// Side on which the rename occurred (`1` = ours / `adds[0]`, `2` = theirs / `adds[1]`).
    pub side: u8,
    pub old_path: String,
    pub new_path: String,
    pub similarity_pct: u8,
}

/// Outcome of algebraic tree merging with Clean Git Materialization Projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlgebraicMergeOutcome {
    /// Valid, `git fsck --full --strict`-clean Git Tree OID written to the object store.
    pub git_tree_oid: Oid,
    /// `Some(manifest)` iff one or more paths remained genuinely conflicted.
    pub conflict_manifest: Option<ConflictManifest>,
    /// Paths resolved automatically via line-level hunk merging.
    pub auto_merged_paths: Vec<String>,
    /// Paths resolved via `.arks/resolvers.toml` deterministic resolvers.
    pub resolver_merged_paths: Vec<String>,
    /// Count of subtrees short-circuited lazily without decoding children.
    pub lazy_subtrees_skipped: usize,
    /// Deterministic renames detected across sides during 3-way tree merging.
    pub detected_renames: Vec<DetectedRename>,
}

const RENAME_CHUNK_MAX_BYTES: usize = 64;
const MAX_RENAME_SIMILARITY_BYTES: usize = 2 * 1024 * 1024;
const RENAME_SIMILARITY_THRESHOLD: u8 = 50;
const MAX_VIRTUAL_BASE_DEPTH: usize = 8;

/// Perform an algebraic N-way tree merge over `root_expr`, writing all merged
/// blobs and trees into `store` and returning a 100% standard Git Tree OID plus
/// an optional lossless `ConflictManifest`.
///
/// NEVER writes `.jjconflict-*` dummy trees into Git.
pub fn merge_trees_algebraic<S>(
    store: &mut S,
    format: ObjectFormat,
    root_expr: &ConflictExpr<Option<Oid>>,
    policy: SameChangePolicy,
    resolvers: &ResolverRegistry,
) -> Result<AlgebraicMergeOutcome, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    let simplified_root = root_expr.simplified(policy);
    let mut ctx = MergeCtx {
        store,
        format,
        oid_kind: match format {
            ObjectFormat::Sha1 => OidKind::Sha1,
            ObjectFormat::Sha256 => OidKind::Sha256,
        },
        policy,
        resolvers,
        conflicts: Vec::new(),
        auto_merged_paths: Vec::new(),
        resolver_merged_paths: Vec::new(),
        lazy_subtrees_skipped: 0,
        rename_overlay: None,
    };

    let detected_renames = if simplified_root.adds.len() == 2
        && simplified_root.removes.len() == 1
        && let Some(base_oid) = simplified_root.removes[0]
    {
        let (overlay, renames) =
            ctx.plan_three_way_renames(base_oid, simplified_root.adds[0], simplified_root.adds[1])?;
        ctx.rename_overlay = overlay;
        renames
    } else {
        Vec::new()
    };

    let git_tree_oid = ctx.merge_subtree("", &simplified_root)?;
    ctx.conflicts
        .sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.kind.cmp(&b.kind)));
    ctx.auto_merged_paths.sort();
    ctx.auto_merged_paths.dedup();
    ctx.resolver_merged_paths.sort();
    ctx.resolver_merged_paths.dedup();

    let conflict_manifest = if ctx.conflicts.is_empty() {
        None
    } else {
        Some(ConflictManifest {
            root_tree_expr: simplified_root.map(|opt| opt.map(|o| o.to_hex())),
            paths: ctx.conflicts,
        })
    };

    Ok(AlgebraicMergeOutcome {
        git_tree_oid,
        conflict_manifest,
        auto_merged_paths: ctx.auto_merged_paths,
        resolver_merged_paths: ctx.resolver_merged_paths,
        lazy_subtrees_skipped: ctx.lazy_subtrees_skipped,
        detected_renames,
    })
}

/// Compute all Lowest Common Ancestors (minimal common ancestors) of commits `a` and `b`.
///
/// Uses cycle-safe BFS traversal and shallow-boundary tolerance (missing parent commits
/// outside the object store terminate cleanly without panicking).
/// Returns LCAs sorted deterministically by lowercase hex OID.
pub fn find_all_lcas<S>(
    store: &S,
    oid_kind: OidKind,
    a: &Oid,
    b: &Oid,
) -> Result<Vec<Oid>, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    find_all_lcas_between_sets(store, oid_kind, &[*a], &[*b])
}

/// Merge two commits using recursive virtual-base construction across all Lowest Common
/// Ancestors (handling criss-cross diamond DAGs without false merge conflicts).
pub fn merge_commits_with_lcas<S>(
    store: &mut S,
    format: ObjectFormat,
    commit_a: &Oid,
    commit_b: &Oid,
    policy: SameChangePolicy,
    resolvers: &ResolverRegistry,
) -> Result<AlgebraicMergeOutcome, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    let oid_kind = match format {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let tree_a = load_commit(store, commit_a)?.tree;
    let tree_b = load_commit(store, commit_b)?.tree;
    let lcas = find_all_lcas(store, oid_kind, commit_a, commit_b)?;
    let virtual_base = build_virtual_base_tree(store, format, oid_kind, &lcas, resolvers, 0)?;
    let root_expr = ConflictExpr::three_way(virtual_base, Some(tree_a), Some(tree_b));
    merge_trees_algebraic(store, format, &root_expr, policy, resolvers)
}

fn load_commit<S>(store: &S, oid: &Oid) -> Result<Commit, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    let raw = store.get(oid)?;
    if raw.kind != ObjectKind::Commit {
        return Err(KineticError::InvalidFormat(format!(
            "expected commit object for {}, got {:?}",
            oid.to_hex(),
            raw.kind
        )));
    }
    Ok(Commit::decode(&raw.payload)?)
}

fn collect_ancestors<S>(
    store: &S,
    oid_kind: OidKind,
    roots: &[Oid],
    parents_map: &mut HashMap<Oid, Vec<Oid>>,
) -> Result<HashSet<Oid>, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    let mut visited: HashSet<Oid> = HashSet::new();
    let mut queue: VecDeque<Oid> = VecDeque::new();
    for &root in roots {
        if root.kind() != oid_kind {
            return Err(KineticError::InvalidFormat(format!(
                "commit OID {} kind mismatch (expected {:?})",
                root.to_hex(),
                oid_kind
            )));
        }
        if visited.insert(root) {
            queue.push_back(root);
        }
    }
    while let Some(cur) = queue.pop_front() {
        let parents = if let Some(cached) = parents_map.get(&cur) {
            cached.clone()
        } else {
            let commit = load_commit(store, &cur)?;
            let mut present_parents = Vec::with_capacity(commit.parents.len());
            for parent in commit.parents {
                if parent.kind() != oid_kind {
                    return Err(KineticError::InvalidFormat(format!(
                        "parent OID {} kind mismatch (expected {:?})",
                        parent.to_hex(),
                        oid_kind
                    )));
                }
                if store.exists(&parent)? {
                    present_parents.push(parent);
                }
            }
            parents_map.insert(cur, present_parents.clone());
            present_parents
        };
        for parent in parents {
            if visited.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    Ok(visited)
}

fn find_all_lcas_between_sets<S>(
    store: &S,
    oid_kind: OidKind,
    roots_a: &[Oid],
    roots_b: &[Oid],
) -> Result<Vec<Oid>, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    let mut parents_map: HashMap<Oid, Vec<Oid>> = HashMap::new();
    let anc_a = collect_ancestors(store, oid_kind, roots_a, &mut parents_map)?;
    let anc_b = collect_ancestors(store, oid_kind, roots_b, &mut parents_map)?;

    let mut common: Vec<Oid> = anc_a
        .iter()
        .copied()
        .filter(|oid| anc_b.contains(oid))
        .collect();
    common.sort_by_key(Oid::to_hex);
    if common.len() <= 1 {
        return Ok(common);
    }

    // Mark every commit strictly reachable from any commit in `common` via >= 1 parent edge.
    let mut strict_ancestors: HashSet<Oid> = HashSet::new();
    let mut queue: VecDeque<Oid> = VecDeque::new();
    for &c in &common {
        if let Some(parents) = parents_map.get(&c) {
            for &p in parents {
                if strict_ancestors.insert(p) {
                    queue.push_back(p);
                }
            }
        }
    }
    while let Some(cur) = queue.pop_front() {
        if let Some(parents) = parents_map.get(&cur) {
            for &p in parents {
                if strict_ancestors.insert(p) {
                    queue.push_back(p);
                }
            }
        }
    }

    let lcas: Vec<Oid> = common
        .iter()
        .copied()
        .filter(|c| !strict_ancestors.contains(c))
        .collect();
    if lcas.is_empty() {
        // Defensive fallback for adversarial cyclic parent graphs: return deterministically.
        Ok(common.into_iter().take(1).collect())
    } else {
        Ok(lcas)
    }
}

fn build_virtual_base_tree<S>(
    store: &mut S,
    format: ObjectFormat,
    oid_kind: OidKind,
    lcas: &[Oid],
    resolvers: &ResolverRegistry,
    depth: usize,
) -> Result<Option<Oid>, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    match lcas {
        [] => Ok(None),
        [single] => Ok(Some(load_commit(store, single)?.tree)),
        [first, rest @ ..] => {
            let mut acc_tree = load_commit(store, first)?.tree;
            if depth >= MAX_VIRTUAL_BASE_DEPTH {
                return Ok(Some(acc_tree));
            }
            let mut acc_commits = vec![*first];
            for next_lca in rest {
                let next_tree = load_commit(store, next_lca)?.tree;
                let nested_lcas =
                    find_all_lcas_between_sets(store, oid_kind, &acc_commits, &[*next_lca])?;
                let nested_base = build_virtual_base_tree(
                    store,
                    format,
                    oid_kind,
                    &nested_lcas,
                    resolvers,
                    depth + 1,
                )?;
                let expr = ConflictExpr::three_way(nested_base, Some(acc_tree), Some(next_tree));
                let merged = merge_trees_algebraic(
                    store,
                    format,
                    &expr,
                    SameChangePolicy::Accept,
                    resolvers,
                )?;
                acc_tree = merged.git_tree_oid;
                acc_commits.push(*next_lca);
            }
            Ok(Some(acc_tree))
        }
    }
}

/// Compute clean-room deterministic similarity percentage (`0..=100`) between two
/// byte slices using multiset line + 64-byte chunk frequency overlap:
/// `(200 * shared_bytes) / (a.len() + b.len())`.
pub fn similarity_percent(a: &[u8], b: &[u8]) -> u8 {
    if a.is_empty() && b.is_empty() {
        return 100;
    }
    let total = (a.len() as u128).saturating_add(b.len() as u128);
    if total == 0 || a.is_empty() || b.is_empty() {
        return 0;
    }
    if a == b {
        return 100;
    }
    let map_a = build_chunk_multiset(a);
    let map_b = build_chunk_multiset(b);
    let mut shared_bytes: u128 = 0;
    let mut it_a = map_a.iter();
    let mut it_b = map_b.iter();
    let mut cur_a = it_a.next();
    let mut cur_b = it_b.next();
    while let (Some((ka, ca)), Some((kb, cb))) = (cur_a, cur_b) {
        match ka.cmp(kb) {
            Ordering::Less => cur_a = it_a.next(),
            Ordering::Greater => cur_b = it_b.next(),
            Ordering::Equal => {
                let common = (*ca).min(*cb) as u128;
                shared_bytes = shared_bytes.saturating_add(common.saturating_mul(ka.len() as u128));
                cur_a = it_a.next();
                cur_b = it_b.next();
            }
        }
    }
    let pct = shared_bytes.saturating_mul(200) / total;
    pct.min(100) as u8
}

/// Partition `bytes` into deterministic non-overlapping chunks ending at `\n`
/// (inclusive) or after `RENAME_CHUNK_MAX_BYTES` (64) bytes, whichever comes first.
fn build_chunk_multiset(bytes: &[u8]) -> BTreeMap<&[u8], usize> {
    let mut map: BTreeMap<&[u8], usize> = BTreeMap::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let limit = (i + RENAME_CHUNK_MAX_BYTES).min(bytes.len());
        let mut end = i;
        while end < limit {
            let b = bytes[end];
            end += 1;
            if b == b'\n' {
                break;
            }
        }
        *map.entry(&bytes[i..end]).or_insert(0) += 1;
        i = end;
    }
    map
}

struct BlobFingerprint {
    len: usize,
    chunks: BTreeMap<Vec<u8>, usize>,
}

impl BlobFingerprint {
    fn from_bytes(bytes: &[u8]) -> Self {
        let mut chunks: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
        for (slice, count) in build_chunk_multiset(bytes) {
            chunks.insert(slice.to_vec(), count);
        }
        Self {
            len: bytes.len(),
            chunks,
        }
    }

    fn similarity_pct(&self, other: &Self) -> u8 {
        if self.len == 0 && other.len == 0 {
            return 100;
        }
        if self.len == 0 || other.len == 0 {
            return 0;
        }
        let min_len = self.len.min(other.len);
        let max_len = self.len.max(other.len);
        // Exact bound: `200 * min_len / (min_len + max_len) < 50` iff `max_len > 3 * min_len`.
        if max_len > min_len.saturating_mul(3) {
            return 0;
        }
        let total = (self.len as u128).saturating_add(other.len as u128);
        let mut shared_bytes: u128 = 0;
        let mut it_a = self.chunks.iter();
        let mut it_b = other.chunks.iter();
        let mut cur_a = it_a.next();
        let mut cur_b = it_b.next();
        while let (Some((ka, ca)), Some((kb, cb))) = (cur_a, cur_b) {
            match ka.cmp(kb) {
                Ordering::Less => cur_a = it_a.next(),
                Ordering::Greater => cur_b = it_b.next(),
                Ordering::Equal => {
                    let common = (*ca).min(*cb) as u128;
                    shared_bytes =
                        shared_bytes.saturating_add(common.saturating_mul(ka.len() as u128));
                    cur_a = it_a.next();
                    cur_b = it_b.next();
                }
            }
        }
        let pct = shared_bytes.saturating_mul(200) / total;
        pct.min(100) as u8
    }
}

#[derive(Debug, Default)]
struct ThreeWayDiff {
    ours_deleted: BTreeMap<String, (TreeMode, Oid)>,
    ours_added: BTreeMap<String, (TreeMode, Oid)>,
    theirs_deleted: BTreeMap<String, (TreeMode, Oid)>,
    theirs_added: BTreeMap<String, (TreeMode, Oid)>,
}

fn load_tree_map_from_store<S>(
    store: &S,
    oid_kind: OidKind,
    tree_oid: Option<Oid>,
) -> Result<BTreeMap<String, (TreeMode, Oid)>, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    let Some(oid) = tree_oid else {
        return Ok(BTreeMap::new());
    };
    let raw = store.get(&oid)?;
    if raw.kind != ObjectKind::Tree {
        return Err(KineticError::InvalidFormat(format!(
            "expected tree object for {}, got {:?}",
            oid.to_hex(),
            raw.kind
        )));
    }
    let tree = Tree::decode(&raw.payload, oid_kind)?;
    let mut map = BTreeMap::new();
    for e in tree.entries {
        map.insert(e.name, (e.mode, e.oid));
    }
    Ok(map)
}

fn lookup_leaf_in_tree<S>(
    store: &S,
    oid_kind: OidKind,
    root: Option<Oid>,
    path: &str,
) -> Result<Option<(TreeMode, Oid)>, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    let Some(mut cur_oid) = root else {
        return Ok(None);
    };
    let mut components = path.split('/').peekable();
    while let Some(comp) = components.next() {
        let raw = store.get(&cur_oid)?;
        if raw.kind != ObjectKind::Tree {
            return Ok(None);
        }
        let Some((mode, oid)) = Tree::find_raw_entry(&raw.payload, oid_kind, comp.as_bytes())?
        else {
            return Ok(None);
        };
        if components.peek().is_some() {
            if !mode.is_tree() {
                return Ok(None);
            }
            cur_oid = oid;
        } else if mode.is_tree() {
            return Ok(None);
        } else {
            return Ok(Some((mode, oid)));
        }
    }
    Ok(None)
}

/// Lazy 3-way diff walk that skips subtrees whose OIDs match across all three trees
/// without decoding them, collecting only leaf deletions and additions on each side.
fn collect_three_way_diff<S>(
    store: &S,
    oid_kind: OidKind,
    prefix: &str,
    base: Option<Oid>,
    ours: Option<Oid>,
    theirs: Option<Oid>,
    out: &mut ThreeWayDiff,
) -> Result<(), KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    if base == ours && base == theirs {
        return Ok(());
    }

    let base_map = load_tree_map_from_store(store, oid_kind, base)?;
    let ours_owned = if ours == base {
        None
    } else {
        Some(load_tree_map_from_store(store, oid_kind, ours)?)
    };
    let ours_map = ours_owned.as_ref().unwrap_or(&base_map);
    let theirs_owned = if theirs == base || theirs == ours {
        None
    } else {
        Some(load_tree_map_from_store(store, oid_kind, theirs)?)
    };
    let theirs_map = if theirs == base {
        &base_map
    } else if theirs == ours {
        ours_map
    } else {
        theirs_owned.as_ref().unwrap_or(&base_map)
    };

    let mut all_names: BTreeSet<&str> = BTreeSet::new();
    all_names.extend(base_map.keys().map(String::as_str));
    all_names.extend(ours_map.keys().map(String::as_str));
    all_names.extend(theirs_map.keys().map(String::as_str));

    for name in all_names {
        let b = base_map.get(name).copied();
        let o = ours_map.get(name).copied();
        let t = theirs_map.get(name).copied();
        if b == o && b == t {
            continue;
        }
        let full_path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };

        let sub_b = b.filter(|(m, _)| m.is_tree()).map(|(_, oid)| oid);
        let sub_o = o.filter(|(m, _)| m.is_tree()).map(|(_, oid)| oid);
        let sub_t = t.filter(|(m, _)| m.is_tree()).map(|(_, oid)| oid);
        if sub_b.is_some() || sub_o.is_some() || sub_t.is_some() {
            collect_three_way_diff(store, oid_kind, &full_path, sub_b, sub_o, sub_t, out)?;
        }

        let b_leaf = b.filter(|(m, _)| !m.is_tree());
        let o_leaf = o.filter(|(m, _)| !m.is_tree());
        let t_leaf = t.filter(|(m, _)| !m.is_tree());
        match (b_leaf, o_leaf) {
            (Some(entry), None) => {
                out.ours_deleted.insert(full_path.clone(), entry);
            }
            (None, Some(entry)) => {
                out.ours_added.insert(full_path.clone(), entry);
            }
            _ => {}
        }
        match (b_leaf, t_leaf) {
            (Some(entry), None) => {
                out.theirs_deleted.insert(full_path, entry);
            }
            (None, Some(entry)) => {
                out.theirs_added.insert(full_path, entry);
            }
            _ => {}
        }
    }
    Ok(())
}

fn rename_kind_bucket(mode: TreeMode) -> Option<u8> {
    match mode {
        TreeMode::File | TreeMode::Executable => Some(0),
        TreeMode::Symlink => Some(1),
        TreeMode::Tree | TreeMode::Gitlink => None,
    }
}

/// Deterministic two-phase rename detector for a single merge side:
/// - Phase 1: exact OID match (`100%`) across compatible kinds (`Regular/Exec`, `Symlink`),
///   with lexicographic `(old_path, new_path)` tie-breaking.
/// - Phase 2: multiset line + 64-byte chunk similarity (`>= 50%`) across remaining non-binary
///   regular/executable blobs `<= 2 MiB`, greedily paired by `(Reverse(pct), old_path, new_path)`.
fn detect_side_renames<S>(
    store: &S,
    side: u8,
    deleted: &BTreeMap<String, (TreeMode, Oid)>,
    added: &BTreeMap<String, (TreeMode, Oid)>,
) -> Result<Vec<DetectedRename>, KineticError>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    let mut renames = Vec::new();
    let mut matched_del: BTreeSet<String> = BTreeSet::new();
    let mut matched_add: BTreeSet<String> = BTreeSet::new();

    // Phase 1: exact OID match (100% similarity) with lexicographic `(old_path, new_path)` order.
    let mut added_by_oid: HashMap<(u8, Oid), VecDeque<String>> = HashMap::new();
    for (new_path, &(mode, oid)) in added {
        if let Some(bucket) = rename_kind_bucket(mode) {
            added_by_oid
                .entry((bucket, oid))
                .or_default()
                .push_back(new_path.clone());
        }
    }
    for (old_path, &(mode, oid)) in deleted {
        let Some(bucket) = rename_kind_bucket(mode) else {
            continue;
        };
        if let Some(queue) = added_by_oid.get_mut(&(bucket, oid))
            && let Some(new_path) = queue.pop_front()
        {
            matched_del.insert(old_path.clone());
            matched_add.insert(new_path.clone());
            renames.push(DetectedRename {
                side,
                old_path: old_path.clone(),
                new_path,
                similarity_pct: 100,
            });
        }
    }

    // Phase 2: content similarity >= 50% on remaining non-binary regular/exec blobs <= 2 MiB.
    let mut rem_del: Vec<(String, BlobFingerprint)> = Vec::new();
    for (old_path, &(mode, oid)) in deleted {
        if matched_del.contains(old_path) || !matches!(mode, TreeMode::File | TreeMode::Executable)
        {
            continue;
        }
        let raw = store.get(&oid)?;
        if raw.kind != ObjectKind::Blob
            || raw.payload.is_empty()
            || raw.payload.len() > MAX_RENAME_SIMILARITY_BYTES
            || is_binary_blob(&raw.payload)
        {
            continue;
        }
        rem_del.push((old_path.clone(), BlobFingerprint::from_bytes(&raw.payload)));
    }
    let mut rem_add: Vec<(String, BlobFingerprint)> = Vec::new();
    for (new_path, &(mode, oid)) in added {
        if matched_add.contains(new_path) || !matches!(mode, TreeMode::File | TreeMode::Executable)
        {
            continue;
        }
        let raw = store.get(&oid)?;
        if raw.kind != ObjectKind::Blob
            || raw.payload.is_empty()
            || raw.payload.len() > MAX_RENAME_SIMILARITY_BYTES
            || is_binary_blob(&raw.payload)
        {
            continue;
        }
        rem_add.push((new_path.clone(), BlobFingerprint::from_bytes(&raw.payload)));
    }

    if !rem_del.is_empty() && !rem_add.is_empty() {
        let mut candidates: Vec<(Reverse<u8>, usize, usize)> = Vec::new();
        for (di, (_, del_fp)) in rem_del.iter().enumerate() {
            for (ai, (_, add_fp)) in rem_add.iter().enumerate() {
                let pct = del_fp.similarity_pct(add_fp);
                if pct >= RENAME_SIMILARITY_THRESHOLD {
                    candidates.push((Reverse(pct), di, ai));
                }
            }
        }
        // `rem_del` and `rem_add` come from BTreeMaps so index order == lexicographic path order.
        candidates.sort();
        let mut used_del = vec![false; rem_del.len()];
        let mut used_add = vec![false; rem_add.len()];
        for (Reverse(pct), di, ai) in candidates {
            if used_del[di] || used_add[ai] {
                continue;
            }
            used_del[di] = true;
            used_add[ai] = true;
            renames.push(DetectedRename {
                side,
                old_path: rem_del[di].0.clone(),
                new_path: rem_add[ai].0.clone(),
                similarity_pct: pct,
            });
        }
    }

    renames.sort_by(|a, b| {
        a.side
            .cmp(&b.side)
            .then_with(|| a.old_path.cmp(&b.old_path))
            .then_with(|| a.new_path.cmp(&b.new_path))
    });
    Ok(renames)
}

#[derive(Debug, Default)]
struct RenameOverlay {
    /// Leaf paths whose normal 3-way merge is suppressed because the rename
    /// planner owns their disposition.
    suppressed_paths: BTreeSet<String>,
    /// Resolved or materialized leaf entries to place at their destination paths.
    injected_leaves: BTreeMap<String, (TreeMode, Oid)>,
    /// Ancestor directory prefixes containing at least one suppressed or injected path.
    affected_dirs: BTreeSet<String>,
    /// Ancestor directory prefixes containing at least one injected leaf strictly underneath.
    injected_dirs: BTreeSet<String>,
    /// Immediate child names per directory prefix needed to reach injected leaves.
    injected_children: BTreeMap<String, BTreeSet<String>>,
}

impl RenameOverlay {
    fn suppress(&mut self, path: &str) {
        self.suppressed_paths.insert(path.to_string());
        Self::mark_ancestors(path, &mut self.affected_dirs, None);
    }

    fn inject(&mut self, path: &str, entry: (TreeMode, Oid)) {
        self.injected_leaves.insert(path.to_string(), entry);
        Self::mark_ancestors(path, &mut self.affected_dirs, None);
        Self::mark_ancestors(
            path,
            &mut self.injected_dirs,
            Some(&mut self.injected_children),
        );
    }

    fn mark_ancestors(
        path: &str,
        dirs: &mut BTreeSet<String>,
        mut children: Option<&mut BTreeMap<String, BTreeSet<String>>>,
    ) {
        let mut parent = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for (idx, part) in parts.iter().enumerate() {
            if let Some(child_map) = children.as_deref_mut() {
                child_map
                    .entry(parent.clone())
                    .or_default()
                    .insert((*part).to_string());
            }
            if idx + 1 < parts.len() {
                dirs.insert(parent.clone());
                if parent.is_empty() {
                    parent.push_str(part);
                } else {
                    parent.push('/');
                    parent.push_str(part);
                }
                dirs.insert(parent.clone());
            } else {
                dirs.insert(parent.clone());
            }
        }
    }

    fn has_override_at_or_under(&self, path: &str) -> bool {
        if path.is_empty() {
            !self.suppressed_paths.is_empty() || !self.injected_leaves.is_empty()
        } else {
            self.suppressed_paths.contains(path)
                || self.injected_leaves.contains_key(path)
                || self.affected_dirs.contains(path)
        }
    }

    fn has_affected_under(&self, dir: &str) -> bool {
        self.affected_dirs.contains(dir)
    }

    fn has_injected_under(&self, dir: &str) -> bool {
        self.injected_dirs.contains(dir)
    }

    fn injected_child_names(&self, dir: &str) -> Option<&BTreeSet<String>> {
        self.injected_children.get(dir)
    }
}

struct MergeCtx<'a, S> {
    store: &'a mut S,
    format: ObjectFormat,
    oid_kind: OidKind,
    policy: SameChangePolicy,
    resolvers: &'a ResolverRegistry,
    conflicts: Vec<PathConflict>,
    auto_merged_paths: Vec<String>,
    resolver_merged_paths: Vec<String>,
    lazy_subtrees_skipped: usize,
    rename_overlay: Option<RenameOverlay>,
}

impl<S> MergeCtx<'_, S>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    fn has_override_at_or_under(&self, path: &str) -> bool {
        self.rename_overlay
            .as_ref()
            .is_some_and(|ov| ov.has_override_at_or_under(path))
    }

    fn has_affected_under(&self, dir: &str) -> bool {
        self.rename_overlay
            .as_ref()
            .is_some_and(|ov| ov.has_affected_under(dir))
    }

    fn has_injected_under(&self, dir: &str) -> bool {
        self.rename_overlay
            .as_ref()
            .is_some_and(|ov| ov.has_injected_under(dir))
    }

    fn injected_leaf_at(&self, path: &str) -> Option<(TreeMode, Oid)> {
        self.rename_overlay
            .as_ref()
            .and_then(|ov| ov.injected_leaves.get(path).copied())
    }

    fn is_suppressed_path(&self, path: &str) -> bool {
        self.rename_overlay
            .as_ref()
            .is_some_and(|ov| ov.suppressed_paths.contains(path))
    }

    fn plan_three_way_renames(
        &mut self,
        base_oid: Oid,
        ours: Option<Oid>,
        theirs: Option<Oid>,
    ) -> Result<(Option<RenameOverlay>, Vec<DetectedRename>), KineticError> {
        let mut diff = ThreeWayDiff::default();
        collect_three_way_diff(
            self.store,
            self.oid_kind,
            "",
            Some(base_oid),
            ours,
            theirs,
            &mut diff,
        )?;

        let ours_renames = if !diff.ours_deleted.is_empty() && !diff.ours_added.is_empty() {
            detect_side_renames(self.store, 1, &diff.ours_deleted, &diff.ours_added)?
        } else {
            Vec::new()
        };
        let theirs_renames = if !diff.theirs_deleted.is_empty() && !diff.theirs_added.is_empty() {
            detect_side_renames(self.store, 2, &diff.theirs_deleted, &diff.theirs_added)?
        } else {
            Vec::new()
        };

        if ours_renames.is_empty() && theirs_renames.is_empty() {
            return Ok((None, Vec::new()));
        }

        let mut ours_by_old: BTreeMap<String, String> = BTreeMap::new();
        let mut ours_by_new: BTreeMap<String, String> = BTreeMap::new();
        for r in &ours_renames {
            ours_by_old.insert(r.old_path.clone(), r.new_path.clone());
            ours_by_new.insert(r.new_path.clone(), r.old_path.clone());
        }
        let mut theirs_by_old: BTreeMap<String, String> = BTreeMap::new();
        let mut theirs_by_new: BTreeMap<String, String> = BTreeMap::new();
        for r in &theirs_renames {
            theirs_by_old.insert(r.old_path.clone(), r.new_path.clone());
            theirs_by_new.insert(r.new_path.clone(), r.old_path.clone());
        }

        let mut detected_renames = ours_renames;
        detected_renames.extend(theirs_renames);
        detected_renames.sort_by(|a, b| {
            a.side
                .cmp(&b.side)
                .then_with(|| a.old_path.cmp(&b.old_path))
                .then_with(|| a.new_path.cmp(&b.new_path))
        });

        let mut overlay = RenameOverlay::default();
        let mut handled_ours_old: BTreeSet<String> = BTreeSet::new();
        let mut handled_theirs_old: BTreeSet<String> = BTreeSet::new();

        // Step A: `rename/rename(2->1)` where distinct source files rename to the same destination.
        for (dest, ours_old) in &ours_by_new {
            let Some(theirs_old) = theirs_by_new.get(dest) else {
                continue;
            };
            if ours_old == theirs_old {
                continue;
            }
            overlay.suppress(ours_old);
            overlay.suppress(theirs_old);
            overlay.suppress(dest);

            let b_a = lookup_leaf_in_tree(self.store, self.oid_kind, Some(base_oid), ours_old)?;
            let o_x = lookup_leaf_in_tree(self.store, self.oid_kind, ours, dest)?;
            let t_a = if theirs_by_old.contains_key(ours_old) {
                None
            } else {
                lookup_leaf_in_tree(self.store, self.oid_kind, theirs, ours_old)?
            };
            let ours_cand = if let Some(t_a_entry) = t_a {
                self.premerge_candidate_for_collision(b_a, o_x, Some(t_a_entry))?
            } else {
                o_x
            };

            let b_b = lookup_leaf_in_tree(self.store, self.oid_kind, Some(base_oid), theirs_old)?;
            let o_b = if ours_by_old.contains_key(theirs_old) {
                None
            } else {
                lookup_leaf_in_tree(self.store, self.oid_kind, ours, theirs_old)?
            };
            let t_x = lookup_leaf_in_tree(self.store, self.oid_kind, theirs, dest)?;
            let theirs_cand = if let Some(o_b_entry) = o_b {
                self.premerge_candidate_for_collision(b_b, Some(o_b_entry), t_x)?
            } else {
                t_x
            };

            if let Some(materialized) =
                self.materialize_two_way_collision(ours_cand, theirs_cand)?
            {
                overlay.inject(dest, materialized);
            }
            let expr = ConflictExpr::three_way(None, ours_cand, theirs_cand);
            self.record_conflict(dest, &expr, "rename/rename(2->1)");

            handled_ours_old.insert(ours_old.clone());
            handled_theirs_old.insert(theirs_old.clone());
        }

        // Step B: All remaining renamed sources (identical rename, 1->2, rename/delete, rename/modify, rename/add).
        let mut all_old_paths: BTreeSet<String> = BTreeSet::new();
        all_old_paths.extend(ours_by_old.keys().cloned());
        all_old_paths.extend(theirs_by_old.keys().cloned());

        for old_path in all_old_paths {
            let ours_dest = ours_by_old
                .get(&old_path)
                .filter(|_| !handled_ours_old.contains(&old_path))
                .cloned();
            let theirs_dest = theirs_by_old
                .get(&old_path)
                .filter(|_| !handled_theirs_old.contains(&old_path))
                .cloned();

            match (ours_dest, theirs_dest) {
                (None, None) => {}
                (Some(dest_o), Some(dest_t)) if dest_o == dest_t => {
                    // Identical rename `old_path -> dest_o` on both sides.
                    overlay.suppress(&old_path);
                    overlay.suppress(&dest_o);
                    let b_a =
                        lookup_leaf_in_tree(self.store, self.oid_kind, Some(base_oid), &old_path)?;
                    let o_b = lookup_leaf_in_tree(self.store, self.oid_kind, ours, &dest_o)?;
                    let t_b = lookup_leaf_in_tree(self.store, self.oid_kind, theirs, &dest_o)?;

                    if self.policy == SameChangePolicy::Strict && o_b == t_b && o_b == b_a {
                        let expr = ConflictExpr::three_way(None, o_b, t_b);
                        self.record_conflict(&dest_o, &expr, "rename/modify");
                        if let Some(entry) = o_b {
                            overlay.inject(&dest_o, entry);
                        }
                    } else {
                        let expr = ConflictExpr::three_way(b_a, o_b, t_b).simplified(self.policy);
                        if let Some(resolved_opt) = expr.as_resolved() {
                            if let Some(entry) = *resolved_opt {
                                overlay.inject(&dest_o, entry);
                                self.auto_merged_paths.push(dest_o);
                            }
                        } else if let Some(entry) =
                            self.resolve_renamed_leaf(&dest_o, &expr, "rename/modify")?
                        {
                            overlay.inject(&dest_o, entry);
                        }
                    }
                }
                (Some(dest_o), Some(dest_t)) => {
                    // `rename/rename(1->2)`: same source renamed to two distinct destinations.
                    overlay.suppress(&old_path);
                    overlay.suppress(&dest_o);
                    overlay.suppress(&dest_t);
                    let b_a =
                        lookup_leaf_in_tree(self.store, self.oid_kind, Some(base_oid), &old_path)?;
                    let o_dest = lookup_leaf_in_tree(self.store, self.oid_kind, ours, &dest_o)?;
                    let t_dest = lookup_leaf_in_tree(self.store, self.oid_kind, theirs, &dest_t)?;

                    let t_extra = lookup_leaf_in_tree(self.store, self.oid_kind, theirs, &dest_o)?;
                    if let Some(extra) = t_extra {
                        if let Some(mat) =
                            self.materialize_two_way_collision(o_dest, Some(extra))?
                        {
                            overlay.inject(&dest_o, mat);
                        }
                        let add_expr = ConflictExpr::three_way(None, o_dest, Some(extra));
                        self.record_conflict(&dest_o, &add_expr, "add/add");
                    } else if let Some(entry) = o_dest {
                        overlay.inject(&dest_o, entry);
                    }

                    let o_extra = lookup_leaf_in_tree(self.store, self.oid_kind, ours, &dest_t)?;
                    if let Some(extra) = o_extra {
                        if let Some(mat) =
                            self.materialize_two_way_collision(Some(extra), t_dest)?
                        {
                            overlay.inject(&dest_t, mat);
                        }
                        let add_expr = ConflictExpr::three_way(None, Some(extra), t_dest);
                        self.record_conflict(&dest_t, &add_expr, "add/add");
                    } else if let Some(entry) = t_dest {
                        overlay.inject(&dest_t, entry);
                    }

                    let expr = ConflictExpr::three_way(b_a, o_dest, t_dest);
                    self.record_conflict(&old_path, &expr, "rename/rename(1->2)");
                }
                (Some(dest), None) => {
                    overlay.suppress(&old_path);
                    overlay.suppress(&dest);
                    let b_a =
                        lookup_leaf_in_tree(self.store, self.oid_kind, Some(base_oid), &old_path)?;
                    let o_dest = lookup_leaf_in_tree(self.store, self.oid_kind, ours, &dest)?;

                    if let Some(other_dest) = theirs_by_old.get(&old_path) {
                        // Theirs also renamed `old_path` to `other_dest` (already handled in 2->1).
                        let t_other =
                            lookup_leaf_in_tree(self.store, self.oid_kind, theirs, other_dest)?;
                        if let Some(entry) = o_dest {
                            overlay.inject(&dest, entry);
                        }
                        let expr = ConflictExpr::three_way(b_a, o_dest, t_other);
                        self.record_conflict(&old_path, &expr, "rename/rename(1->2)");
                        continue;
                    }

                    let t_old = lookup_leaf_in_tree(self.store, self.oid_kind, theirs, &old_path)?;
                    let t_dest = lookup_leaf_in_tree(self.store, self.oid_kind, theirs, &dest)?;
                    match (t_old, t_dest) {
                        (None, None) => {
                            // `rename/delete`
                            if let Some(entry) = o_dest {
                                overlay.inject(&dest, entry);
                            }
                            let expr = ConflictExpr::three_way(b_a, o_dest, None);
                            self.record_conflict(&dest, &expr, "rename/delete");
                        }
                        (None, Some(t_d)) => {
                            // `rename/delete` combined with unrelated add at `dest`.
                            if let Some(mat) =
                                self.materialize_two_way_collision(o_dest, Some(t_d))?
                            {
                                overlay.inject(&dest, mat);
                            }
                            let expr = ConflictExpr::three_way(b_a, o_dest, Some(t_d));
                            self.record_conflict(&dest, &expr, "rename/delete");
                        }
                        (Some(t_o), None) => {
                            // `rename/modify` (side 1 renamed `old_path -> dest`, side 2 kept `old_path`).
                            let expr = ConflictExpr::three_way(b_a, o_dest, Some(t_o))
                                .simplified(self.policy);
                            if let Some(resolved_opt) = expr.as_resolved() {
                                if let Some(entry) = *resolved_opt {
                                    overlay.inject(&dest, entry);
                                    self.auto_merged_paths.push(dest);
                                }
                            } else if let Some(entry) =
                                self.resolve_renamed_leaf(&dest, &expr, "rename/modify")?
                            {
                                overlay.inject(&dest, entry);
                            }
                        }
                        (Some(t_o), Some(t_d)) => {
                            // `rename/add`: side 1 renamed `old_path -> dest` while side 2 independently added `dest`.
                            let r_cand =
                                self.premerge_candidate_for_collision(b_a, o_dest, Some(t_o))?;
                            if let Some(mat) =
                                self.materialize_two_way_collision(r_cand, Some(t_d))?
                            {
                                overlay.inject(&dest, mat);
                            }
                            let expr = ConflictExpr::three_way(None, r_cand, Some(t_d));
                            self.record_conflict(&dest, &expr, "add/add");
                        }
                    }
                }
                (None, Some(dest)) => {
                    overlay.suppress(&old_path);
                    overlay.suppress(&dest);
                    let b_a =
                        lookup_leaf_in_tree(self.store, self.oid_kind, Some(base_oid), &old_path)?;
                    let t_dest = lookup_leaf_in_tree(self.store, self.oid_kind, theirs, &dest)?;

                    if let Some(other_dest) = ours_by_old.get(&old_path) {
                        // Ours also renamed `old_path` to `other_dest` (already handled in 2->1).
                        let o_other =
                            lookup_leaf_in_tree(self.store, self.oid_kind, ours, other_dest)?;
                        if let Some(entry) = t_dest {
                            overlay.inject(&dest, entry);
                        }
                        let expr = ConflictExpr::three_way(b_a, o_other, t_dest);
                        self.record_conflict(&old_path, &expr, "rename/rename(1->2)");
                        continue;
                    }

                    let o_old = lookup_leaf_in_tree(self.store, self.oid_kind, ours, &old_path)?;
                    let o_dest = lookup_leaf_in_tree(self.store, self.oid_kind, ours, &dest)?;
                    match (o_old, o_dest) {
                        (None, None) => {
                            // Symmetric `rename/delete` (side 2 renamed, side 1 deleted).
                            if let Some(entry) = t_dest {
                                overlay.inject(&dest, entry);
                            }
                            let expr = ConflictExpr::three_way(b_a, None, t_dest);
                            self.record_conflict(&dest, &expr, "rename/delete");
                        }
                        (None, Some(o_d)) => {
                            if let Some(mat) =
                                self.materialize_two_way_collision(Some(o_d), t_dest)?
                            {
                                overlay.inject(&dest, mat);
                            }
                            let expr = ConflictExpr::three_way(b_a, Some(o_d), t_dest);
                            self.record_conflict(&dest, &expr, "rename/delete");
                        }
                        (Some(o_o), None) => {
                            // Symmetric `rename/modify` (side 2 renamed `old_path -> dest`, side 1 kept `old_path`).
                            let expr = ConflictExpr::three_way(b_a, Some(o_o), t_dest)
                                .simplified(self.policy);
                            if let Some(resolved_opt) = expr.as_resolved() {
                                if let Some(entry) = *resolved_opt {
                                    overlay.inject(&dest, entry);
                                    self.auto_merged_paths.push(dest);
                                }
                            } else if let Some(entry) =
                                self.resolve_renamed_leaf(&dest, &expr, "rename/modify")?
                            {
                                overlay.inject(&dest, entry);
                            }
                        }
                        (Some(o_o), Some(o_d)) => {
                            // Symmetric `rename/add`.
                            let r_cand =
                                self.premerge_candidate_for_collision(b_a, Some(o_o), t_dest)?;
                            if let Some(mat) =
                                self.materialize_two_way_collision(Some(o_d), r_cand)?
                            {
                                overlay.inject(&dest, mat);
                            }
                            let expr = ConflictExpr::three_way(None, Some(o_d), r_cand);
                            self.record_conflict(&dest, &expr, "add/add");
                        }
                    }
                }
            }
        }

        Ok((Some(overlay), detected_renames))
    }

    /// Pre-merge a renamed file with concurrent edits to its source path before a
    /// `rename/rename(2->1)` or `rename/add` collision so no edits are silently dropped.
    fn premerge_candidate_for_collision(
        &mut self,
        base: Option<(TreeMode, Oid)>,
        ours_side: Option<(TreeMode, Oid)>,
        theirs_side: Option<(TreeMode, Oid)>,
    ) -> Result<Option<(TreeMode, Oid)>, KineticError> {
        let expr = ConflictExpr::three_way(base, ours_side, theirs_side)
            .simplified(SameChangePolicy::Accept);
        if let Some(resolved) = expr.as_resolved() {
            return Ok(*resolved);
        }
        let (Some((om, oo)), Some((tm, to))) = (ours_side, theirs_side) else {
            return Ok(ours_side.or(theirs_side));
        };
        if matches!(om, TreeMode::File | TreeMode::Executable)
            && matches!(tm, TreeMode::File | TreeMode::Executable)
        {
            let ob = self.store.get(&oo)?.payload;
            let tb = self.store.get(&to)?.payload;
            let bb = match base {
                Some((_, bo)) => self.store.get(&bo)?.payload,
                None => Vec::new(),
            };
            if !is_binary_blob(&ob) && !is_binary_blob(&tb) && !is_binary_blob(&bb) {
                let merged = merge_text_three_way(&bb, &ob, &tb);
                let oid = self
                    .store
                    .put(self.format, &RawObject::new(ObjectKind::Blob, merged.bytes))?;
                let mode_expr = ConflictExpr::three_way(base.map(|(m, _)| m), Some(om), Some(tm))
                    .simplified(SameChangePolicy::Accept);
                let mode = mode_expr.as_resolved().and_then(|o| *o).unwrap_or(om);
                return Ok(Some((mode, oid)));
            }
        }
        Ok(Some((om, oo)))
    }

    /// Materialize a deterministic Git blob for two colliding non-ancestor entries
    /// (used for `rename/rename(2->1)` and `rename/add` conflicts).
    fn materialize_two_way_collision(
        &mut self,
        ours_cand: Option<(TreeMode, Oid)>,
        theirs_cand: Option<(TreeMode, Oid)>,
    ) -> Result<Option<(TreeMode, Oid)>, KineticError> {
        let (Some((om, oo)), Some((tm, to))) = (ours_cand, theirs_cand) else {
            return Ok(ours_cand.or(theirs_cand));
        };
        if matches!(om, TreeMode::File | TreeMode::Executable)
            && matches!(tm, TreeMode::File | TreeMode::Executable)
        {
            let ob = self.store.get(&oo)?.payload;
            let tb = self.store.get(&to)?.payload;
            if !is_binary_blob(&ob) && !is_binary_blob(&tb) && ob != tb {
                let merged = merge_text_three_way(&[], &ob, &tb);
                let oid = self
                    .store
                    .put(self.format, &RawObject::new(ObjectKind::Blob, merged.bytes))?;
                return Ok(Some((om, oid)));
            }
        }
        Ok(Some((om, oo)))
    }

    fn resolve_renamed_leaf(
        &mut self,
        dest_path: &str,
        expr: &ConflictExpr<Option<(TreeMode, Oid)>>,
        fallback_kind: &str,
    ) -> Result<Option<(TreeMode, Oid)>, KineticError> {
        let name = dest_path.rsplit('/').next().unwrap_or(dest_path);
        let entry = self.resolve_leaf_inner(dest_path, name, expr, fallback_kind)?;
        Ok(entry.map(|te| (te.mode, te.oid)))
    }

    fn empty_tree_oid(&mut self) -> Result<Oid, KineticError> {
        let empty = Tree::new(Vec::new())?;
        let payload = empty.encode()?;
        let oid = self
            .store
            .put(self.format, &RawObject::new(ObjectKind::Tree, payload))?;
        Ok(oid)
    }

    fn load_tree_map(
        &self,
        tree_oid: Option<Oid>,
    ) -> Result<BTreeMap<String, (TreeMode, Oid)>, KineticError> {
        load_tree_map_from_store(self.store, self.oid_kind, tree_oid)
    }

    fn merge_subtree(
        &mut self,
        prefix: &str,
        expr: &ConflictExpr<Option<Oid>>,
    ) -> Result<Oid, KineticError> {
        let simplified = expr.simplified(self.policy);
        if let Some(resolved_opt) = simplified.as_resolved()
            && !self.has_affected_under(prefix)
        {
            if !prefix.is_empty() {
                self.lazy_subtrees_skipped += 1;
            }
            return match resolved_opt {
                Some(oid) => Ok(*oid),
                None => self.empty_tree_oid(),
            };
        }

        // Load entry maps for each unique tree OID referenced in `simplified`.
        let mut add_maps = Vec::with_capacity(simplified.adds.len());
        for &opt in &simplified.adds {
            add_maps.push(self.load_tree_map(opt)?);
        }
        let mut rem_maps = Vec::with_capacity(simplified.removes.len());
        for &opt in &simplified.removes {
            rem_maps.push(self.load_tree_map(opt)?);
        }

        let mut all_names: BTreeSet<String> = BTreeSet::new();
        for m in add_maps.iter().chain(rem_maps.iter()) {
            all_names.extend(m.keys().cloned());
        }
        if let Some(overlay) = &self.rename_overlay
            && let Some(children) = overlay.injected_child_names(prefix)
        {
            all_names.extend(children.iter().cloned());
        }

        let mut out_entries: Vec<TreeEntry> = Vec::new();
        for name in all_names {
            let full_path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };

            if self.has_override_at_or_under(&full_path) {
                if let Some(entry) =
                    self.merge_entry_with_overlay(&full_path, &name, &add_maps, &rem_maps)?
                {
                    out_entries.push(entry);
                }
                continue;
            }

            let entry_adds: Vec<Option<(TreeMode, Oid)>> =
                add_maps.iter().map(|m| m.get(&name).copied()).collect();
            let entry_rems: Vec<Option<(TreeMode, Oid)>> =
                rem_maps.iter().map(|m| m.get(&name).copied()).collect();

            let mut entry_expr = ConflictExpr::new(entry_adds, entry_rems)?;
            entry_expr.simplify(self.policy);

            // Fast path: resolved to single entry or clean deletion.
            if let Some(resolved_opt) = entry_expr.as_resolved() {
                if let Some((mode, oid)) = *resolved_opt {
                    if mode.is_tree() {
                        self.lazy_subtrees_skipped += 1;
                    }
                    out_entries.push(TreeEntry { mode, name, oid });
                }
                continue;
            }

            // Check whether every non-None term is a subtree directory.
            let any_tree = entry_expr
                .adds
                .iter()
                .chain(entry_expr.removes.iter())
                .flatten()
                .any(|(m, _)| m.is_tree());
            let all_non_none_trees = any_tree
                && entry_expr
                    .adds
                    .iter()
                    .chain(entry_expr.removes.iter())
                    .flatten()
                    .all(|(m, _)| m.is_tree());

            if all_non_none_trees {
                let sub_expr = entry_expr.map(|opt| opt.map(|(_, oid)| oid));
                let merged_sub_oid = self.merge_subtree(&full_path, &sub_expr)?;
                let merged_raw = self.store.get(&merged_sub_oid)?;
                let merged_tree = Tree::decode(&merged_raw.payload, self.oid_kind)?;
                if !merged_tree.entries.is_empty() {
                    out_entries.push(TreeEntry {
                        mode: TreeMode::Tree,
                        name,
                        oid: merged_sub_oid,
                    });
                }
                continue;
            }

            // File-vs-directory type conflict: keep deterministic non-tree materialized blob
            // (or first tree) in Canonical Git Plane while recording lossless conflict.
            if any_tree {
                self.record_conflict(&full_path, &entry_expr, "file/dir");
                if let Some((mode, oid)) = entry_expr.adds.iter().flatten().copied().next() {
                    out_entries.push(TreeEntry { mode, name, oid });
                }
                continue;
            }

            // Leaf blob / mode / modify-delete / add-add conflict.
            if let Some(merged_entry) = self.resolve_leaf(&full_path, &name, &entry_expr)? {
                out_entries.push(merged_entry);
            }
        }

        let tree = Tree::new(out_entries)?;
        let payload = tree.encode()?;
        let oid = self
            .store
            .put(self.format, &RawObject::new(ObjectKind::Tree, payload))?;
        Ok(oid)
    }

    /// Merge a single tree entry whose path or descendants are governed by `RenameOverlay`,
    /// cleanly separating directory and leaf planes so file/dir collisions never panic or
    /// violate `Tree::new` uniqueness invariants.
    fn merge_entry_with_overlay(
        &mut self,
        full_path: &str,
        name: &str,
        add_maps: &[BTreeMap<String, (TreeMode, Oid)>],
        rem_maps: &[BTreeMap<String, (TreeMode, Oid)>],
    ) -> Result<Option<TreeEntry>, KineticError> {
        let has_inj_desc = self.has_injected_under(full_path);
        let has_any_tree_term = add_maps
            .iter()
            .chain(rem_maps.iter())
            .any(|m| m.get(name).is_some_and(|(mode, _)| mode.is_tree()));

        let surviving_tree = if has_any_tree_term || has_inj_desc {
            let tree_adds: Vec<Option<Oid>> = add_maps
                .iter()
                .map(|m| {
                    m.get(name)
                        .filter(|(mode, _)| mode.is_tree())
                        .map(|(_, oid)| *oid)
                })
                .collect();
            let tree_rems: Vec<Option<Oid>> = rem_maps
                .iter()
                .map(|m| {
                    m.get(name)
                        .filter(|(mode, _)| mode.is_tree())
                        .map(|(_, oid)| *oid)
                })
                .collect();
            let sub_expr = ConflictExpr::new(tree_adds, tree_rems)?;
            let merged_sub_oid = self.merge_subtree(full_path, &sub_expr)?;
            let merged_raw = self.store.get(&merged_sub_oid)?;
            let merged_tree = Tree::decode(&merged_raw.payload, self.oid_kind)?;
            if merged_tree.entries.is_empty() {
                None
            } else {
                Some(merged_sub_oid)
            }
        } else {
            None
        };

        let injected_leaf = self.injected_leaf_at(full_path);
        let is_suppressed = self.is_suppressed_path(full_path);

        let surviving_leaf = if let Some(inj) = injected_leaf {
            Some(inj)
        } else if is_suppressed {
            None
        } else {
            let leaf_adds: Vec<Option<(TreeMode, Oid)>> = add_maps
                .iter()
                .map(|m| m.get(name).copied().filter(|(mode, _)| !mode.is_tree()))
                .collect();
            let leaf_rems: Vec<Option<(TreeMode, Oid)>> = rem_maps
                .iter()
                .map(|m| m.get(name).copied().filter(|(mode, _)| !mode.is_tree()))
                .collect();
            let leaf_expr = ConflictExpr::new(leaf_adds, leaf_rems)?.simplified(self.policy);
            if let Some(resolved_opt) = leaf_expr.as_resolved() {
                *resolved_opt
            } else if surviving_tree.is_some() {
                // Defer to the single `file/dir` conflict below instead of double-recording.
                leaf_expr
                    .adds
                    .iter()
                    .chain(leaf_expr.removes.iter())
                    .flatten()
                    .copied()
                    .next()
            } else {
                self.resolve_leaf(full_path, name, &leaf_expr)?
                    .map(|te| (te.mode, te.oid))
            }
        };

        match (surviving_tree, surviving_leaf) {
            (None, None) => Ok(None),
            (Some(tree_oid), None) => Ok(Some(TreeEntry {
                mode: TreeMode::Tree,
                name: name.to_string(),
                oid: tree_oid,
            })),
            (None, Some((mode, oid))) => Ok(Some(TreeEntry {
                mode,
                name: name.to_string(),
                oid,
            })),
            (Some(tree_oid), Some((leaf_mode, leaf_oid))) => {
                // Rename destination or ancestor collides with a non-empty directory.
                self.auto_merged_paths.retain(|p| p.as_str() != full_path);
                self.resolver_merged_paths
                    .retain(|p| p.as_str() != full_path);
                let fd_expr = ConflictExpr::three_way(
                    None,
                    Some((TreeMode::Tree, tree_oid)),
                    Some((leaf_mode, leaf_oid)),
                );
                self.record_conflict(full_path, &fd_expr, "file/dir");
                Ok(Some(TreeEntry {
                    mode: TreeMode::Tree,
                    name: name.to_string(),
                    oid: tree_oid,
                }))
            }
        }
    }

    fn resolve_leaf(
        &mut self,
        full_path: &str,
        name: &str,
        expr: &ConflictExpr<Option<(TreeMode, Oid)>>,
    ) -> Result<Option<TreeEntry>, KineticError> {
        self.resolve_leaf_inner(full_path, name, expr, "content")
    }

    fn resolve_leaf_inner(
        &mut self,
        full_path: &str,
        name: &str,
        expr: &ConflictExpr<Option<(TreeMode, Oid)>>,
        content_conflict_kind: &str,
    ) -> Result<Option<TreeEntry>, KineticError> {
        let mode_expr = expr.map(|opt| opt.map(|(m, _)| m)).simplified(self.policy);
        let chosen_mode = mode_expr
            .as_resolved()
            .and_then(|o| *o)
            .or_else(|| expr.adds.iter().flatten().map(|(m, _)| *m).next())
            .unwrap_or(TreeMode::File);

        let all_regular = expr
            .adds
            .iter()
            .chain(expr.removes.iter())
            .flatten()
            .all(|(m, _)| matches!(m, TreeMode::File | TreeMode::Executable));

        let strict_same_change = self.policy == SameChangePolicy::Strict
            && expr.adds.len() > 1
            && expr.adds.windows(2).all(|w| w[0] == w[1]);

        // Load blob bytes for text/resolver merging when all present sides are regular files.
        if all_regular && expr.adds.iter().all(Option::is_some) {
            let mut add_blobs: Vec<Vec<u8>> = Vec::with_capacity(expr.adds.len());
            for (_, oid) in expr.adds.iter().flatten() {
                add_blobs.push(self.store.get(oid)?.payload);
            }
            let mut rem_blobs: Vec<Option<Vec<u8>>> = Vec::with_capacity(expr.removes.len());
            for opt in &expr.removes {
                match opt {
                    Some((_, oid)) => rem_blobs.push(Some(self.store.get(oid)?.payload)),
                    None => rem_blobs.push(None),
                }
            }

            // 1. Try pluggable deterministic resolvers (`.arks/resolvers.toml`).
            let add_slices: Vec<Option<&[u8]>> =
                add_blobs.iter().map(|b| Some(b.as_slice())).collect();
            let rem_slices: Vec<Option<&[u8]>> = rem_blobs.iter().map(|b| b.as_deref()).collect();
            if !strict_same_change
                && let Some(resolved_bytes) =
                    self.resolvers
                        .try_resolve(full_path, &add_slices, &rem_slices)?
                && mode_expr.is_resolved()
            {
                let oid = self.store.put(
                    self.format,
                    &RawObject::new(ObjectKind::Blob, resolved_bytes),
                )?;
                self.resolver_merged_paths.push(full_path.to_string());
                return Ok(Some(TreeEntry {
                    mode: chosen_mode,
                    name: name.to_string(),
                    oid,
                }));
            }

            // 2. Try clean-room line-level hunk merge for UTF-8 non-binary text files.
            let is_binary = add_blobs.iter().any(|b| is_binary_blob(b))
                || rem_blobs.iter().flatten().any(|b| is_binary_blob(b));
            if !is_binary {
                let text_merge =
                    merge_text_algebraic_with_policy(&add_blobs, &rem_blobs, self.policy);
                let oid = self.store.put(
                    self.format,
                    &RawObject::new(ObjectKind::Blob, text_merge.bytes),
                )?;
                if !text_merge.has_conflicts && mode_expr.is_resolved() {
                    self.auto_merged_paths.push(full_path.to_string());
                    return Ok(Some(TreeEntry {
                        mode: chosen_mode,
                        name: name.to_string(),
                        oid,
                    }));
                }
                let kind = if !mode_expr.is_resolved() && !text_merge.has_conflicts {
                    "mode"
                } else if content_conflict_kind != "content" {
                    content_conflict_kind
                } else if expr.removes.iter().all(Option::is_none) {
                    "add/add"
                } else if expr.adds.len() > 2 {
                    "n-way"
                } else {
                    "content"
                };
                self.record_conflict(full_path, expr, kind);
                return Ok(Some(TreeEntry {
                    mode: chosen_mode,
                    name: name.to_string(),
                    oid,
                }));
            }
        }

        // Modify/delete, symlink, gitlink, or binary conflict:
        // Record lossless conflict in Kinetic Plane and materialize a valid Git blob
        // (diff3 summary or first non-None side) in Canonical Git Plane.
        let kind = if expr.adds.iter().any(Option::is_none) {
            "modify/delete"
        } else if !mode_expr.is_resolved() {
            let oid_expr = expr.map(|opt| opt.map(|(_, o)| o)).simplified(self.policy);
            if oid_expr.is_resolved() || content_conflict_kind == "content" {
                "mode"
            } else {
                content_conflict_kind
            }
        } else if content_conflict_kind != "content" {
            content_conflict_kind
        } else if expr.removes.iter().all(Option::is_none) {
            "add/add"
        } else {
            "content"
        };
        self.record_conflict(full_path, expr, kind);

        if let Some((mode, oid)) = expr.adds.iter().flatten().copied().next() {
            Ok(Some(TreeEntry {
                mode,
                name: name.to_string(),
                oid,
            }))
        } else {
            Ok(None)
        }
    }

    fn record_conflict(
        &mut self,
        full_path: &str,
        expr: &ConflictExpr<Option<(TreeMode, Oid)>>,
        kind: &str,
    ) {
        let ser_expr = expr.map(|opt| opt.map(|(m, o)| EntryTerm::from_mode_oid(m, &o)));
        self.conflicts.push(PathConflict {
            path: full_path.to_string(),
            expr: ser_expr,
            kind: kind.to_string(),
        });
    }
}

fn is_binary_blob(bytes: &[u8]) -> bool {
    let check_len = bytes.len().min(8000);
    bytes[..check_len].contains(&0) || std::str::from_utf8(bytes).is_err()
}

/// Outcome of clean-room line-level 3-way / N-way algebraic text merging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextMergeResult {
    pub bytes: Vec<u8>,
    pub has_conflicts: bool,
}

/// Iteratively fold `(adds[0] + sum(adds[i+1] - removes[i]))` at the line level.
///
/// Disjoint edits across different line spans merge cleanly without conflict.
/// Overlapping edits emit standard Git diff3 conflict markers so stock `git`
/// and standard editors inspect conflicts naturally.
pub fn merge_text_algebraic(adds: &[Vec<u8>], removes: &[Option<Vec<u8>>]) -> TextMergeResult {
    merge_text_algebraic_with_policy(adds, removes, SameChangePolicy::Accept)
}

fn merge_text_algebraic_with_policy(
    adds: &[Vec<u8>],
    removes: &[Option<Vec<u8>>],
    policy: SameChangePolicy,
) -> TextMergeResult {
    if adds.is_empty() {
        return TextMergeResult {
            bytes: Vec::new(),
            has_conflicts: false,
        };
    }
    if adds.len() == 1 || removes.is_empty() {
        return TextMergeResult {
            bytes: adds[0].clone(),
            has_conflicts: false,
        };
    }

    let mut current = adds[0].clone();
    let mut any_conflict = false;
    for i in 0..removes.len().min(adds.len() - 1) {
        let base = removes[i].as_deref().unwrap_or(&[]);
        let theirs = &adds[i + 1];
        let step = merge_text_three_way_with_policy(base, &current, theirs, policy);
        current = step.bytes;
        any_conflict |= step.has_conflicts;
    }
    TextMergeResult {
        bytes: current,
        has_conflicts: any_conflict,
    }
}

/// Clean-room 3-way line merger using Myers/LCS anchor alignment and diff3 markers.
pub fn merge_text_three_way(base: &[u8], ours: &[u8], theirs: &[u8]) -> TextMergeResult {
    merge_text_three_way_with_policy(base, ours, theirs, SameChangePolicy::Accept)
}

fn merge_text_three_way_with_policy(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
    policy: SameChangePolicy,
) -> TextMergeResult {
    if ours == base {
        return TextMergeResult {
            bytes: theirs.to_vec(),
            has_conflicts: false,
        };
    }
    if theirs == base {
        return TextMergeResult {
            bytes: ours.to_vec(),
            has_conflicts: false,
        };
    }
    if policy == SameChangePolicy::Accept && ours == theirs {
        return TextMergeResult {
            bytes: ours.to_vec(),
            has_conflicts: false,
        };
    }

    let base_lines = split_lines_keep_eol(base);
    let ours_lines = split_lines_keep_eol(ours);
    let theirs_lines = split_lines_keep_eol(theirs);

    let o_edits = compute_line_edits(&base_lines, &ours_lines);
    let t_edits = compute_line_edits(&base_lines, &theirs_lines);

    // Collect change spans over base coordinates [start, end).
    let mut o_idx = 0usize;
    let mut t_idx = 0usize;
    let mut b_pos = 0usize;
    let mut out: Vec<u8> = Vec::with_capacity(ours.len().max(theirs.len()));
    let mut has_conflicts = false;

    while o_idx < o_edits.len() || t_idx < t_edits.len() {
        let next_o = o_edits.get(o_idx).map(|e| e.base_start);
        let next_t = t_edits.get(t_idx).map(|e| e.base_start);
        let next_start = match (next_o, next_t) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };

        // Emit unchanged base lines prior to `next_start`.
        for line in &base_lines[b_pos..next_start] {
            out.extend_from_slice(line);
        }

        // Gather maximal overlapping cluster across `o_edits` and `t_edits`.
        let cluster_start = next_start;
        let mut cluster_end = next_start;
        let o_cluster_start = o_idx;
        let t_cluster_start = t_idx;

        loop {
            let mut extended = false;
            while o_idx < o_edits.len() {
                let e = &o_edits[o_idx];
                let overlaps = e.base_start == cluster_start
                    || e.base_start < cluster_end
                    || (e.base_start == cluster_end && e.base_start == e.base_end);
                if overlaps {
                    cluster_end = cluster_end.max(e.base_end);
                    o_idx += 1;
                    extended = true;
                } else {
                    break;
                }
            }
            while t_idx < t_edits.len() {
                let e = &t_edits[t_idx];
                let overlaps = e.base_start == cluster_start
                    || e.base_start < cluster_end
                    || (e.base_start == cluster_end && e.base_start == e.base_end);
                if overlaps {
                    cluster_end = cluster_end.max(e.base_end);
                    t_idx += 1;
                    extended = true;
                } else {
                    break;
                }
            }
            if !extended {
                break;
            }
        }

        let o_slice = &o_edits[o_cluster_start..o_idx];
        let t_slice = &t_edits[t_cluster_start..t_idx];

        let o_chunk = materialize_side_chunk(
            &base_lines,
            &ours_lines,
            cluster_start,
            cluster_end,
            o_slice,
        );
        let t_chunk = materialize_side_chunk(
            &base_lines,
            &theirs_lines,
            cluster_start,
            cluster_end,
            t_slice,
        );

        if o_slice.is_empty() {
            out.extend_from_slice(&t_chunk);
        } else if t_slice.is_empty() || (policy == SameChangePolicy::Accept && o_chunk == t_chunk) {
            out.extend_from_slice(&o_chunk);
        } else {
            has_conflicts = true;
            let mut base_chunk = Vec::new();
            for line in &base_lines[cluster_start..cluster_end] {
                base_chunk.extend_from_slice(line);
            }
            out.extend_from_slice(b"<<<<<<< ours\n");
            out.extend_from_slice(&o_chunk);
            if !o_chunk.is_empty() && !o_chunk.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.extend_from_slice(b"||||||| base\n");
            out.extend_from_slice(&base_chunk);
            if !base_chunk.is_empty() && !base_chunk.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.extend_from_slice(b"=======\n");
            out.extend_from_slice(&t_chunk);
            if !t_chunk.is_empty() && !t_chunk.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.extend_from_slice(b">>>>>>> theirs\n");
        }
        b_pos = cluster_end;
    }

    for line in &base_lines[b_pos..] {
        out.extend_from_slice(line);
    }

    TextMergeResult {
        bytes: out,
        has_conflicts,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LineEdit {
    pub(crate) base_start: usize,
    pub(crate) base_end: usize,
    pub(crate) side_start: usize,
    pub(crate) side_end: usize,
}

pub(crate) fn split_lines_keep_eol(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            lines.push(&bytes[start..=i]);
            start = i + 1;
        }
    }
    if start < bytes.len() {
        lines.push(&bytes[start..]);
    }
    lines
}

fn materialize_side_chunk(
    base_lines: &[&[u8]],
    side_lines: &[&[u8]],
    cluster_start: usize,
    cluster_end: usize,
    edits: &[LineEdit],
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = cluster_start;
    for e in edits {
        for line in &base_lines[cursor..e.base_start] {
            out.extend_from_slice(line);
        }
        for line in &side_lines[e.side_start..e.side_end] {
            out.extend_from_slice(line);
        }
        cursor = e.base_end;
    }
    for line in &base_lines[cursor..cluster_end] {
        out.extend_from_slice(line);
    }
    out
}

/// Compute minimal contiguous line edits between `base` and `side` using
/// prefix/suffix trimming + Myers O((N+M)D) shortest edit script.
pub(crate) fn compute_line_edits(base: &[&[u8]], side: &[&[u8]]) -> Vec<LineEdit> {
    let mut prefix = 0usize;
    while prefix < base.len() && prefix < side.len() && base[prefix] == side[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < base.len() - prefix
        && suffix < side.len() - prefix
        && base[base.len() - 1 - suffix] == side[side.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let b_mid = &base[prefix..base.len() - suffix];
    let s_mid = &side[prefix..side.len() - suffix];
    if b_mid.is_empty() && s_mid.is_empty() {
        return Vec::new();
    }
    if b_mid.is_empty() || s_mid.is_empty() {
        return vec![LineEdit {
            base_start: prefix,
            base_end: base.len() - suffix,
            side_start: prefix,
            side_end: side.len() - suffix,
        }];
    }

    let n = b_mid.len();
    let m = s_mid.len();
    let max_d = n + m;
    // Guard extreme pathological inputs (>100k mismatched lines) with one chunk replace.
    if max_d > 100_000 {
        return vec![LineEdit {
            base_start: prefix,
            base_end: base.len() - suffix,
            side_start: prefix,
            side_end: side.len() - suffix,
        }];
    }

    let offset = max_d as isize;
    let mut v = vec![0usize; 2 * max_d + 1];
    let mut trace: Vec<Vec<usize>> = Vec::new();

    let mut found_d = max_d;
    'outer: for d in 0..=max_d {
        trace.push(v.clone());
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let k_idx = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[k_idx - 1] < v[k_idx + 1]) {
                v[k_idx + 1]
            } else {
                v[k_idx - 1] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && b_mid[x] == s_mid[y] {
                x += 1;
                y += 1;
            }
            v[k_idx] = x;
            if x >= n && y >= m {
                found_d = d;
                break 'outer;
            }
            k += 2;
        }
    }

    // Backtrack Myers trace into matched anchor pairs `(bx, sy)`.
    let mut ops: Vec<(u8, usize, usize)> = Vec::new(); // 0=eq, 1=del, 2=ins
    let mut x = n;
    let mut y = m;
    for d in (1..=found_d).rev() {
        let prev_v = &trace[d];
        let k = x as isize - y as isize;
        let d_i = d as isize;
        let k_idx = (k + offset) as usize;
        let prev_k = if k == -d_i || (k != d_i && prev_v[k_idx - 1] < prev_v[k_idx + 1]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = prev_v[(prev_k + offset) as usize];
        let prev_y = (prev_x as isize - prev_k) as usize;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push((0, x, y));
        }
        if x == prev_x {
            y -= 1;
            ops.push((2, x, y));
        } else {
            x -= 1;
            ops.push((1, x, y));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        ops.push((0, x, y));
    }
    ops.reverse();

    // Group non-equal ops into contiguous `LineEdit` spans.
    let mut edits = Vec::new();
    let mut i = 0usize;
    let mut cur_b = 0usize;
    let mut cur_s = 0usize;
    while i < ops.len() {
        if ops[i].0 == 0 {
            cur_b += 1;
            cur_s += 1;
            i += 1;
            continue;
        }
        let b_start = cur_b;
        let s_start = cur_s;
        while i < ops.len() && ops[i].0 != 0 {
            if ops[i].0 == 1 {
                cur_b += 1;
            } else {
                cur_s += 1;
            }
            i += 1;
        }
        edits.push(LineEdit {
            base_start: prefix + b_start,
            base_end: prefix + cur_b,
            side_start: prefix + s_start,
            side_end: prefix + cur_s,
        });
    }
    edits
}

#[cfg(test)]
mod tests {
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

    fn read_blob_at(
        store: &MemoryObjectStore,
        tree: Oid,
        path: &str,
    ) -> Option<(TreeMode, Vec<u8>)> {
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
}
