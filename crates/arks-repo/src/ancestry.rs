//! First-parent ancestry helpers over the commit graph.
//!
//! Cite: <https://git-scm.com/docs/gitrevisions>
//! Ownership: Ring 4 — graph walk, not CLI porcelain.

use crate::RepoError;
use crate::repo::Repository;
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use std::collections::HashSet;

/// True when `ancestor` appears on the first-parent chain from `tip` (inclusive).
pub fn is_ancestor_first_parent(
    repo: &Repository,
    ancestor: &Oid,
    tip: &Oid,
) -> Result<bool, RepoError> {
    let mut oid = *tip;
    loop {
        if oid == *ancestor {
            return Ok(true);
        }
        if repo.is_shallow_commit(&oid) {
            return Ok(false);
        }
        let obj = repo.get_object(&oid)?;
        if obj.kind != ObjectKind::Commit {
            return Ok(false);
        }
        let c = Commit::decode(&obj.payload).map_err(RepoError::Object)?;
        match c.parents.first() {
            Some(p) => oid = *p,
            None => return Ok(false),
        }
    }
}

/// All ancestors of `tip` (inclusive), walking every parent edge.
pub fn ancestor_set(repo: &Repository, tip: Oid) -> Result<HashSet<Oid>, RepoError> {
    let mut set = HashSet::new();
    let mut stack = vec![tip];
    while let Some(oid) = stack.pop() {
        if !set.insert(oid) {
            continue;
        }
        if repo.is_shallow_commit(&oid) {
            continue;
        }
        let obj = repo.get_object(&oid)?;
        if obj.kind != ObjectKind::Commit {
            continue;
        }
        let commit = Commit::decode(&obj.payload).map_err(RepoError::Object)?;
        stack.extend(commit.parents);
    }
    Ok(set)
}

/// Best-effort merge-base: first commit on `b`'s ancestry (including `b`) that
/// is an ancestor of `a`. Cite: <https://git-scm.com/docs/git-merge-base>
pub fn merge_base_oid(repo: &Repository, a: &Oid, b: &Oid) -> Result<Option<Oid>, RepoError> {
    let a_anc = ancestor_set(repo, *a)?;
    let mut stack = vec![*b];
    let mut seen = HashSet::new();
    while let Some(oid) = stack.pop() {
        if !seen.insert(oid) {
            continue;
        }
        if a_anc.contains(&oid) {
            return Ok(Some(oid));
        }
        if repo.is_shallow_commit(&oid) {
            continue;
        }
        let obj = repo.get_object(&oid)?;
        if obj.kind != ObjectKind::Commit {
            continue;
        }
        let commit = Commit::decode(&obj.payload).map_err(RepoError::Object)?;
        stack.extend(commit.parents);
    }
    Ok(None)
}

/// Set of OIDs on the first-parent chain from `tip` (inclusive).
pub fn first_parent_set(repo: &Repository, tip: Oid) -> Result<HashSet<Oid>, RepoError> {
    let mut set = HashSet::new();
    let mut oid = tip;
    loop {
        if !set.insert(oid) {
            break;
        }
        if repo.is_shallow_commit(&oid) {
            break;
        }
        let obj = repo.get_object(&oid)?;
        if obj.kind != ObjectKind::Commit {
            break;
        }
        let commit = Commit::decode(&obj.payload).map_err(RepoError::Object)?;
        match commit.parents.first() {
            Some(parent) => oid = *parent,
            None => break,
        }
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{RawObject, Signature};
    use arks_store::{ObjectFormat, ObjectStore};
    use tempfile::TempDir;

    fn make_commit(tree: Oid, parents: Vec<Oid>, msg: &str) -> Vec<u8> {
        let sig = Signature {
            name: "Test".into(),
            email: "test@example.com".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        Commit {
            tree,
            parents,
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: msg.into(),
        }
        .encode()
        .unwrap()
    }

    #[test]
    fn ancestry_stops_at_shallow_boundary_with_missing_parent() {
        let dir = TempDir::new().unwrap();
        let git_dir = dir.path().join(".git");
        std::fs::create_dir_all(git_dir.join("objects")).unwrap();
        std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let mut repo = Repository::open(&git_dir).unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject {
                    kind: ObjectKind::Tree,
                    payload: Vec::new(),
                },
            )
            .unwrap();
        let missing_parent = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
        let shallow_commit = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject {
                    kind: ObjectKind::Commit,
                    payload: make_commit(tree_oid, vec![missing_parent], "shallow base\n"),
                },
            )
            .unwrap();
        let child_commit = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject {
                    kind: ObjectKind::Commit,
                    payload: make_commit(tree_oid, vec![shallow_commit], "child\n"),
                },
            )
            .unwrap();

        // Mark shallow_commit in $GIT_COMMON_DIR/shallow.
        std::fs::write(
            git_dir.join("shallow"),
            format!("{}\n", shallow_commit.to_hex()),
        )
        .unwrap();
        let repo = Repository::open(&git_dir).unwrap();

        assert!(repo.is_shallow_commit(&shallow_commit));
        assert!(!repo.is_shallow_commit(&child_commit));

        let anc = ancestor_set(&repo, child_commit).unwrap();
        assert_eq!(anc.len(), 2);
        assert!(anc.contains(&child_commit));
        assert!(anc.contains(&shallow_commit));
        assert!(!anc.contains(&missing_parent));

        assert_eq!(
            merge_base_oid(&repo, &child_commit, &shallow_commit).unwrap(),
            Some(shallow_commit)
        );
        assert!(is_ancestor_first_parent(&repo, &shallow_commit, &child_commit).unwrap());
        assert!(!is_ancestor_first_parent(&repo, &missing_parent, &child_commit).unwrap());
        assert_eq!(first_parent_set(&repo, child_commit).unwrap().len(), 2);
    }
}
