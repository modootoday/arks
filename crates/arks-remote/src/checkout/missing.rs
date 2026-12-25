//! The objects that a checkout of a commit needs and that are not there (partial clone).

use super::read_commit;
use crate::error::RemoteError;
use arks_object::{ObjectKind, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::HashSet;

/// Collect missing object OIDs needed to materialize `commit`'s HEAD tree.
///
/// Historical name retained; for `tree:0` this may include nested trees.
/// Prefer [`missing_checkout_oids`] at new call sites.
pub fn missing_blob_oids(repo: &Repository, commit: &Oid) -> Result<Vec<Oid>, RemoteError> {
    missing_checkout_oids(repo, commit)
}

/// Collect missing tree + blob OIDs needed to materialize `commit`'s HEAD tree.
///
/// Used by partial-clone checkout backfill for `blob:none` and `tree:0`.
/// When a nested tree is absent, its OID is listed and recursion stops there
/// until a later demand-fetch round.
pub fn missing_checkout_oids(repo: &Repository, commit: &Oid) -> Result<Vec<Oid>, RemoteError> {
    let parsed = read_commit(repo, commit)?;
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    collect_missing_checkout_oids(repo, &parsed.tree, &mut missing, &mut seen)?;
    Ok(missing)
}

fn collect_missing_checkout_oids(
    repo: &Repository,
    tree_oid: &Oid,
    missing: &mut Vec<Oid>,
    seen: &mut HashSet<Oid>,
) -> Result<(), RemoteError> {
    if !seen.insert(*tree_oid) {
        return Ok(());
    }
    let present = repo
        .store()
        .exists(tree_oid)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    if !present {
        missing.push(*tree_oid);
        return Ok(());
    }
    let obj = repo
        .store()
        .get_shared(tree_oid)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    if obj.kind != ObjectKind::Tree {
        return Err(RemoteError::Protocol(format!(
            "object {} is not a tree",
            tree_oid.to_hex()
        )));
    }
    let tree =
        Tree::decode(&obj.payload, OidKind::Sha1).map_err(|e| RemoteError::Msg(e.to_string()))?;
    for entry in tree.entries {
        match entry.mode {
            TreeMode::Tree => collect_missing_checkout_oids(repo, &entry.oid, missing, seen)?,
            TreeMode::File | TreeMode::Executable | TreeMode::Symlink => {
                if !seen.insert(entry.oid) {
                    continue;
                }
                let blob_present = repo
                    .store()
                    .exists(&entry.oid)
                    .map_err(|e| RemoteError::Msg(e.to_string()))?;
                if !blob_present {
                    missing.push(entry.oid);
                }
            }
            TreeMode::Gitlink => {}
        }
    }
    Ok(())
}
