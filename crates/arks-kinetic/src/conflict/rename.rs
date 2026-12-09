//! Deterministic rename detection, chunk similarity scoring, and 3-way rename overlay planning.

use super::{
    ConflictExpr, DetectedRename, MergeCtx, SameChangePolicy, is_binary_blob,
    load_tree_map_from_store, merge_text_three_way,
};
use crate::error::KineticError;
use arks_object::{ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_store::ObjectStore;
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

const RENAME_CHUNK_MAX_BYTES: usize = 64;
const MAX_RENAME_SIMILARITY_BYTES: usize = 2 * 1024 * 1024;
const RENAME_SIMILARITY_THRESHOLD: u8 = 50;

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

pub(super) fn lookup_leaf_in_tree<S>(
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
pub(super) struct RenameOverlay {
    /// Leaf paths whose normal 3-way merge is suppressed because the rename
    /// planner owns their disposition.
    pub(super) suppressed_paths: BTreeSet<String>,
    /// Resolved or materialized leaf entries to place at their destination paths.
    pub(super) injected_leaves: BTreeMap<String, (TreeMode, Oid)>,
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

    pub(super) fn has_override_at_or_under(&self, path: &str) -> bool {
        if path.is_empty() {
            !self.suppressed_paths.is_empty() || !self.injected_leaves.is_empty()
        } else {
            self.suppressed_paths.contains(path)
                || self.injected_leaves.contains_key(path)
                || self.affected_dirs.contains(path)
        }
    }

    pub(super) fn has_affected_under(&self, dir: &str) -> bool {
        self.affected_dirs.contains(dir)
    }

    pub(super) fn has_injected_under(&self, dir: &str) -> bool {
        self.injected_dirs.contains(dir)
    }

    pub(super) fn injected_child_names(&self, dir: &str) -> Option<&BTreeSet<String>> {
        self.injected_children.get(dir)
    }
}

impl<S> MergeCtx<'_, S>
where
    S: ObjectStore<Error = arks_store::StoreError>,
{
    pub(super) fn plan_three_way_renames(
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
}
