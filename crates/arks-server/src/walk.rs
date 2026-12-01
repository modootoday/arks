//! Walk commit/tree/blob closure for pack generation, with optional
//! partial-clone object filtering (`blob:none`, `blob:limit=<n>`, `tree:<depth>`).
//!
//! Primary: <https://git-scm.com/docs/git-rev-list#Documentation/git-rev-list.txt---filterltfilter-specgt>,
//! <https://git-scm.com/docs/partial-clone>.

use crate::error::ServerError;
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::Oid;
use std::collections::{HashMap, HashSet};

/// Claimed partial-clone filter-spec subset for `upload-pack` (v1 & v2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFilter {
    /// Omit all blobs reached via tree traversal (`blob:none`).
    BlobNone,
    /// Omit all blobs reached via tree traversal whose size is `>= limit` bytes (`blob:limit=<n>[k|m|g]`).
    BlobLimit(u64),
    /// Omit all trees and blobs at depth `>= max_depth` from each commit's root tree (`tree:<depth>`).
    TreeDepth(usize),
}

impl ObjectFilter {
    /// Parse a Git wire filter-spec (`blob:none`, `blob:limit=<n>[k|m|g]`, `tree:<depth>`).
    /// Unrecognized specs fail closed per standards-first honesty.
    pub fn parse(spec: &str) -> Result<Self, ServerError> {
        let s = spec.trim();
        if s == "blob:none" {
            return Ok(Self::BlobNone);
        }
        if let Some(rest) = s.strip_prefix("tree:") {
            let depth = rest
                .parse::<usize>()
                .map_err(|_| ServerError::Protocol(format!("invalid tree filter depth: {s}")))?;
            return Ok(Self::TreeDepth(depth));
        }
        if let Some(rest) = s.strip_prefix("blob:limit=") {
            let bytes = parse_size_bytes(rest)
                .ok_or_else(|| ServerError::Protocol(format!("invalid blob:limit filter: {s}")))?;
            return Ok(Self::BlobLimit(bytes));
        }
        Err(ServerError::Protocol(format!(
            "unsupported upload-pack filter-spec: {s}"
        )))
    }
}

fn parse_size_bytes(raw: &str) -> Option<u64> {
    if raw.is_empty() {
        return None;
    }
    let (digits, mult) = match raw.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&raw[..raw.len() - 1], 1024u64),
        Some(b'm' | b'M') => (&raw[..raw.len() - 1], 1024u64 * 1024),
        Some(b'g' | b'G') => (&raw[..raw.len() - 1], 1024u64 * 1024 * 1024),
        _ => (raw, 1u64),
    };
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(mult)
}

#[derive(Debug, Clone, Copy)]
enum WalkNode {
    /// Directly requested `want` OID (never omitted by traversal filter).
    Tip(Oid),
    /// Reachable commit or tag object.
    CommitOrTag(Oid),
    /// Reachable tree object at `depth` from a commit's root tree (`0` = root tree).
    Tree { oid: Oid, depth: usize },
    /// Reachable blob object at `depth` from a commit's root tree (`1` = root entry).
    Blob { oid: Oid, depth: usize },
}

pub fn collect_closure<F>(tips: &[Oid], get: F) -> Result<Vec<RawObject>, ServerError>
where
    F: FnMut(&Oid) -> Result<Option<RawObject>, ServerError>,
{
    collect_closure_filtered(tips, None, get)
}

pub fn collect_closure_filtered<F>(
    tips: &[Oid],
    filter: Option<ObjectFilter>,
    mut get: F,
) -> Result<Vec<RawObject>, ServerError>
where
    F: FnMut(&Oid) -> Result<Option<RawObject>, ServerError>,
{
    let mut emitted = HashSet::new();
    let mut visited_non_tree = HashSet::new();
    // Track minimum depth visited for each tree so DAG convergence at a shallower
    // depth still expands entries allowed by `tree:<depth>`.
    let mut min_tree_depth: HashMap<Oid, usize> = HashMap::new();
    let mut stack: Vec<WalkNode> = tips.iter().copied().map(WalkNode::Tip).collect();
    let mut out = Vec::new();

    while let Some(node) = stack.pop() {
        let (oid, is_tip, tree_depth) = match node {
            WalkNode::Tip(id) => (id, true, 0usize),
            WalkNode::CommitOrTag(id) => {
                if !visited_non_tree.insert(id) {
                    continue;
                }
                (id, false, 0usize)
            }
            WalkNode::Tree { oid, depth } => {
                if let Some(ObjectFilter::TreeDepth(max_depth)) = filter {
                    if depth >= max_depth {
                        continue;
                    }
                }
                if min_tree_depth.get(&oid).is_some_and(|&prev| prev <= depth) {
                    continue;
                }
                min_tree_depth.insert(oid, depth);
                (oid, false, depth)
            }
            WalkNode::Blob { oid, depth } => {
                if let Some(ObjectFilter::BlobNone) = filter {
                    continue;
                }
                if let Some(ObjectFilter::TreeDepth(max_depth)) = filter {
                    if depth >= max_depth {
                        continue;
                    }
                }
                if !visited_non_tree.insert(oid) {
                    continue;
                }
                (oid, false, depth)
            }
        };

        let Some(obj) = get(&oid)? else {
            return Err(ServerError::Protocol(format!(
                "missing object {}",
                oid.to_hex()
            )));
        };

        if !is_tip && obj.kind == ObjectKind::Blob {
            match filter {
                Some(ObjectFilter::BlobNone) => continue,
                Some(ObjectFilter::BlobLimit(limit)) if (obj.payload.len() as u64) >= limit => {
                    continue;
                }
                _ => {}
            }
        }

        match obj.kind {
            ObjectKind::Commit => {
                let commit = Commit::decode(&obj.payload)
                    .map_err(|e| ServerError::Protocol(e.to_string()))?;
                stack.push(WalkNode::Tree {
                    oid: commit.tree,
                    depth: 0,
                });
                for parent in commit.parents {
                    stack.push(WalkNode::CommitOrTag(parent));
                }
            }
            ObjectKind::Tree => {
                let tree = Tree::decode(&obj.payload, oid.kind())
                    .map_err(|e| ServerError::Protocol(e.to_string()))?;
                let child_depth = tree_depth.saturating_add(1);
                for entry in tree.entries {
                    if entry.mode == TreeMode::Gitlink {
                        continue;
                    }
                    if entry.mode == TreeMode::Tree {
                        stack.push(WalkNode::Tree {
                            oid: entry.oid,
                            depth: child_depth,
                        });
                    } else {
                        stack.push(WalkNode::Blob {
                            oid: entry.oid,
                            depth: child_depth,
                        });
                    }
                }
            }
            ObjectKind::Tag => {
                if let Ok(text) = std::str::from_utf8(&obj.payload) {
                    for line in text.lines() {
                        if line.is_empty() {
                            break;
                        }
                        if let Some(hex) = line.strip_prefix("object ") {
                            if let Ok(id) = Oid::from_hex(hex.trim()) {
                                stack.push(WalkNode::CommitOrTag(id));
                            }
                        }
                    }
                }
            }
            ObjectKind::Blob => {}
        }

        if emitted.insert(oid) {
            out.push(obj);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{Signature, TreeEntry};
    use arks_store::{MemoryObjectStore, ObjectFormat, ObjectStore};

    fn seed_nested_commit(format: ObjectFormat) -> (MemoryObjectStore, Oid, Oid, Oid) {
        let mut store = MemoryObjectStore::new();
        let small_blob = RawObject::new(ObjectKind::Blob, b"hi\n".to_vec()); // 3 bytes
        let small_oid = store.put(format, &small_blob).unwrap();
        let large_blob = RawObject::new(ObjectKind::Blob, vec![b'x'; 2048]); // 2 KiB
        let large_oid = store.put(format, &large_blob).unwrap();

        let sub_tree = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "deep.bin".into(),
            oid: large_oid,
        }])
        .unwrap();
        let sub_tree_oid = store
            .put(
                format,
                &RawObject::new(ObjectKind::Tree, sub_tree.encode().unwrap()),
            )
            .unwrap();

        let root_tree = Tree::new(vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "root.txt".into(),
                oid: small_oid,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "sub".into(),
                oid: sub_tree_oid,
            },
        ])
        .unwrap();
        let root_tree_oid = store
            .put(
                format,
                &RawObject::new(ObjectKind::Tree, root_tree.encode().unwrap()),
            )
            .unwrap();

        let sig = Signature {
            name: "arks".into(),
            email: "arks@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: root_tree_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "nested\n".into(),
        };
        let commit_oid = store
            .put(
                format,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();
        (store, commit_oid, small_oid, large_oid)
    }

    #[test]
    fn collect_closure_supports_sha256_tree_and_commit() {
        let (store, commit_oid, _, _) = seed_nested_commit(ObjectFormat::Sha256);
        assert_eq!(commit_oid.to_hex().len(), 64);
        let objs =
            collect_closure_filtered(&[commit_oid], None, |oid| Ok(store.get(oid).ok())).unwrap();
        assert_eq!(objs.len(), 5);
    }

    #[test]
    fn object_filter_blob_none_tree_depth_and_blob_limit_match_git() {
        let (store, commit_oid, _small_oid, large_oid) = seed_nested_commit(ObjectFormat::Sha1);
        let get = |oid: &Oid| Ok(store.get(oid).ok());

        // blob:none → 1 commit + 2 trees, 0 blobs.
        let blob_none = collect_closure_filtered(
            &[commit_oid],
            Some(ObjectFilter::parse("blob:none").unwrap()),
            get,
        )
        .unwrap();
        assert_eq!(blob_none.len(), 3);
        assert!(blob_none.iter().all(|o| o.kind != ObjectKind::Blob));

        // tree:0 → 1 commit only (root tree depth 0 >= 0 omitted).
        let tree0 = collect_closure_filtered(
            &[commit_oid],
            Some(ObjectFilter::parse("tree:0").unwrap()),
            get,
        )
        .unwrap();
        assert_eq!(tree0.len(), 1);
        assert_eq!(tree0[0].kind, ObjectKind::Commit);

        // tree:1 → 1 commit + 1 root tree (depth 0); root.txt & sub at depth 1 omitted.
        let tree1 = collect_closure_filtered(
            &[commit_oid],
            Some(ObjectFilter::parse("tree:1").unwrap()),
            get,
        )
        .unwrap();
        assert_eq!(tree1.len(), 2);

        // tree:2 → commit + root tree + root.txt + sub tree; sub/deep.bin at depth 2 omitted.
        let tree2 = collect_closure_filtered(
            &[commit_oid],
            Some(ObjectFilter::parse("tree:2").unwrap()),
            get,
        )
        .unwrap();
        assert_eq!(tree2.len(), 4);

        // blob:limit=1k → omits 2048-byte large_blob, keeps 3-byte small_blob.
        let limit1k = collect_closure_filtered(
            &[commit_oid],
            Some(ObjectFilter::parse("blob:limit=1k").unwrap()),
            get,
        )
        .unwrap();
        assert_eq!(limit1k.len(), 4);
        assert_eq!(
            limit1k
                .iter()
                .filter(|o| o.kind == ObjectKind::Blob)
                .count(),
            1
        );

        // Directly requested blob tip is never filtered out even under blob:none.
        let direct =
            collect_closure_filtered(&[large_oid], Some(ObjectFilter::BlobNone), get).unwrap();
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].kind, ObjectKind::Blob);

        // Unrecognized filter fails closed.
        assert!(ObjectFilter::parse("sparse:path=foo").is_err());
    }
}
