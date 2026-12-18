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

mod rename;

pub use self::rename::similarity_percent;

use self::rename::RenameOverlay;
use crate::error::KineticError;
use crate::resolvers::ResolverRegistry;
use arks_hash::ObjectFormat;
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_store::ObjectStore;
use serde::{Deserialize, Serialize};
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

const MAX_VIRTUAL_BASE_DEPTH: usize = 8;

/// Policy controlling how concurrent `160000` submodule gitlink advances
/// are resolved in algebraic tree merging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitlinkMergePolicy {
    /// Default: fail closed with a structured `"gitlink"` conflict when distinct OIDs meet.
    #[default]
    FailClosed,
    /// Automatically fast-forward linear submodule advances (`A -> B -> C` -> `C`) while
    /// failing closed on divergent submodule histories.
    AncestorFastForward,
}

/// Callback checking whether submodule commit `older` is an ancestor of `newer` at `subpath`.
pub type GitlinkAncestorFn<'a> = &'a dyn Fn(&str, &Oid, &Oid) -> bool;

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
    merge_trees_algebraic_with_gitlink_policy(
        store,
        format,
        root_expr,
        policy,
        resolvers,
        GitlinkMergePolicy::FailClosed,
        None,
    )
}

/// Variant of [`merge_trees_algebraic`] allowing callers to opt into ancestry-verified
/// gitlink fast-forwarding via [`GitlinkMergePolicy::AncestorFastForward`].
pub fn merge_trees_algebraic_with_gitlink_policy<'a, S>(
    store: &'a mut S,
    format: ObjectFormat,
    root_expr: &ConflictExpr<Option<Oid>>,
    policy: SameChangePolicy,
    resolvers: &'a ResolverRegistry,
    gitlink_policy: GitlinkMergePolicy,
    gitlink_is_ancestor: Option<GitlinkAncestorFn<'a>>,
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
        gitlink_policy,
        gitlink_is_ancestor,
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

struct MergeCtx<'a, S> {
    store: &'a mut S,
    format: ObjectFormat,
    oid_kind: OidKind,
    policy: SameChangePolicy,
    resolvers: &'a ResolverRegistry,
    gitlink_policy: GitlinkMergePolicy,
    gitlink_is_ancestor: Option<GitlinkAncestorFn<'a>>,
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
        let all_gitlink = expr
            .adds
            .iter()
            .chain(expr.removes.iter())
            .flatten()
            .all(|(m, _)| *m == TreeMode::Gitlink);

        if all_gitlink
            && expr.adds.iter().all(Option::is_some)
            && self.gitlink_policy == GitlinkMergePolicy::AncestorFastForward
            && let Some(is_anc) = self.gitlink_is_ancestor
        {
            let mut unique_adds: Vec<Oid> = Vec::new();
            for (_, oid) in expr.adds.iter().flatten() {
                if !unique_adds.contains(oid) {
                    unique_adds.push(*oid);
                }
            }
            let winners: Vec<Oid> = unique_adds
                .iter()
                .copied()
                .filter(|cand| {
                    unique_adds
                        .iter()
                        .all(|other| other == cand || is_anc(full_path, other, cand))
                        && expr
                            .removes
                            .iter()
                            .flatten()
                            .all(|(_, rem)| rem == cand || is_anc(full_path, rem, cand))
                })
                .collect();
            if winners.len() == 1 {
                self.auto_merged_paths.push(full_path.to_string());
                return Ok(Some(TreeEntry {
                    mode: TreeMode::Gitlink,
                    name: name.to_string(),
                    oid: winners[0],
                }));
            }
        }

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
mod tests;

#[cfg(any(test, kani))]
fn multiset_eq_bounded4(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut counts_a = [0u8; 4];
    let mut counts_b = [0u8; 4];
    for &x in a {
        if x >= 4 {
            return false;
        }
        counts_a[usize::from(x)] = counts_a[usize::from(x)].saturating_add(1);
    }
    for &x in b {
        if x >= 4 {
            return false;
        }
        counts_b[usize::from(x)] = counts_b[usize::from(x)].saturating_add(1);
    }
    counts_a == counts_b
}

#[cfg(any(test, kani))]
fn assert_kmerge_identity_law(base: u8, ours: u8, theirs: u8) {
    assert_eq!(
        ConflictExpr::three_way(base, base, theirs).simplified(SameChangePolicy::Accept),
        ConflictExpr::resolved(theirs)
    );
    assert_eq!(
        ConflictExpr::three_way(base, ours, base).simplified(SameChangePolicy::Accept),
        ConflictExpr::resolved(ours)
    );
    assert_eq!(
        ConflictExpr::three_way(base, base, theirs).simplified(SameChangePolicy::Strict),
        ConflictExpr::resolved(theirs)
    );
    assert_eq!(
        ConflictExpr::three_way(base, ours, base).simplified(SameChangePolicy::Strict),
        ConflictExpr::resolved(ours)
    );
}

#[cfg(any(test, kani))]
fn assert_kmerge_same_change_law(base: u8, ours: u8) {
    assert_eq!(
        ConflictExpr::three_way(base, ours, ours).simplified(SameChangePolicy::Accept),
        ConflictExpr::resolved(ours)
    );
    let same_strict =
        ConflictExpr::three_way(base, ours, ours).simplified(SameChangePolicy::Strict);
    if ours == base {
        assert_eq!(same_strict, ConflictExpr::resolved(ours));
    } else {
        assert!(!same_strict.is_resolved());
        assert_eq!(same_strict.adds.len(), same_strict.removes.len() + 1);
    }
}

#[cfg(any(test, kani))]
fn assert_kmerge_commutativity_and_cancel(base: u8, ours: u8, theirs: u8) {
    let ab = ConflictExpr::three_way(base, ours, theirs).simplified(SameChangePolicy::Accept);
    let ba = ConflictExpr::three_way(base, theirs, ours).simplified(SameChangePolicy::Accept);
    assert_eq!(ab.adds.len(), ab.removes.len() + 1);
    assert_eq!(ba.adds.len(), ba.removes.len() + 1);
    assert_eq!(ab.is_resolved(), ba.is_resolved());
    assert_eq!(ab.as_resolved(), ba.as_resolved());
    assert!(multiset_eq_bounded4(&ab.adds, &ba.adds));
    assert!(multiset_eq_bounded4(&ab.removes, &ba.removes));

    let cancel_res = ConflictExpr::new(vec![ours, base], vec![base]);
    assert!(cancel_res.is_ok());
    if let Ok(cancel_expr) = cancel_res {
        assert_eq!(
            cancel_expr.simplified(SameChangePolicy::Strict),
            ConflictExpr::resolved(ours)
        );
    }
}

#[cfg(any(test, kani))]
fn assert_kmerge_revert_law(base: u8, ours: u8, theirs: u8, mode: u8) {
    let orig = ConflictExpr::resolved(base);
    let next = ConflictExpr::resolved(ours);
    match mode {
        0 => {
            let forward = orig
                .apply_delta(&orig, &next)
                .simplified(SameChangePolicy::Accept);
            assert_eq!(forward, next);
            // Since `forward == next`, reverting from `next` proves the exact
            // round-trip without chaining a second symbolic-length `Vec`.
            let back = next
                .apply_delta(&next, &orig)
                .simplified(SameChangePolicy::Accept);
            assert_eq!(back, orig);
        }
        1 => {
            let raw = ConflictExpr::three_way(base, ours, theirs);
            let expr = raw.simplified(SameChangePolicy::Strict);
            let reverted = raw
                .apply_delta(&orig, &next)
                .apply_delta(&next, &orig)
                .simplified(SameChangePolicy::Strict);
            assert_eq!(reverted.adds.len(), reverted.removes.len() + 1);
            assert!(multiset_eq_bounded4(&reverted.adds, &expr.adds));
            assert!(multiset_eq_bounded4(&reverted.removes, &expr.removes));
        }
        _ => {
            let raw = ConflictExpr::three_way(base, ours, theirs);
            let expr = raw.simplified(SameChangePolicy::Strict);
            let direct_restore = next
                .apply_delta(&next, &raw)
                .simplified(SameChangePolicy::Strict);
            assert_eq!(direct_restore.adds.len(), direct_restore.removes.len() + 1);
            assert!(multiset_eq_bounded4(&direct_restore.adds, &expr.adds));
            assert!(multiset_eq_bounded4(&direct_restore.removes, &expr.removes));
        }
    }
}

#[cfg(test)]
mod lattice_proof_tests {
    use super::*;

    #[test]
    fn kmerge_algebraic_lattice_laws_exhaustive_64() {
        let mut checked = 0usize;
        for base in 0u8..4 {
            for ours in 0u8..4 {
                for theirs in 0u8..4 {
                    assert_kmerge_identity_law(base, ours, theirs);
                    assert_kmerge_same_change_law(base, ours);
                    assert_kmerge_commutativity_and_cancel(base, ours, theirs);
                    for mode in 0u8..3 {
                        assert_kmerge_revert_law(base, ours, theirs, mode);
                    }
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, 64);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(8)]
    fn kani_kmerge_conflict_lattice_laws() {
        let law: u8 = kani::any();
        let base: u8 = kani::any();
        let ours: u8 = kani::any();
        let theirs: u8 = kani::any();
        kani::assume(law < 3 && base < 4 && ours < 4 && theirs < 4);
        match law {
            0 => assert_kmerge_identity_law(base, ours, theirs),
            1 => assert_kmerge_same_change_law(base, ours),
            _ => assert_kmerge_commutativity_and_cancel(base, ours, theirs),
        }
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn kani_kmerge_conflict_revert_identity() {
        // By S_4 permutation equivariance of ConflictExpr equality, fixing
        // base = 0, ours in {0, 1}, and theirs in {0, 1, 2} covers every
        // equivalence class of all 64 triples over {0, 1, 2, 3}.
        let mode: u8 = kani::any();
        let ours: u8 = kani::any();
        let theirs: u8 = kani::any();
        kani::assume(mode < 3 && ours < 2 && theirs < 3);
        assert_kmerge_revert_law(0, ours, theirs, mode);
    }
}
