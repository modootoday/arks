//! Ancestry helpers over the commit graph.
//!
//! Cite: <https://git-scm.com/docs/gitrevisions>
//! Ownership: Ring 4 — graph walk, not CLI porcelain.

use crate::RepoError;
use crate::repo::Repository;
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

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

/// The commits read by one search for merge bases, each of them once: the parents and the
/// time of the committer. A commit at a shallow boundary has no parents here.
#[derive(Default)]
struct Graph(HashMap<Oid, (Vec<Oid>, i64)>);

impl Graph {
    fn parents(&mut self, repo: &Repository, oid: Oid) -> Result<&[Oid], RepoError> {
        let (parents, _) = match self.0.entry(oid) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(place) => {
                let object = repo.get_object(&oid)?;
                place.insert(if object.kind == ObjectKind::Commit {
                    let commit = Commit::decode(&object.payload).map_err(RepoError::Object)?;
                    let parents = match repo.is_shallow_commit(&oid) {
                        true => Vec::new(),
                        false => commit.parents,
                    };
                    (parents, commit.committer.timestamp)
                } else {
                    (Vec::new(), 0)
                })
            }
        };
        Ok(parents)
    }

    /// `tip` and all its ancestors.
    fn history(&mut self, repo: &Repository, tip: Oid) -> Result<HashSet<Oid>, RepoError> {
        let mut history = HashSet::new();
        let mut todo = vec![tip];
        while let Some(oid) = todo.pop() {
            if history.insert(oid) {
                todo.extend(self.parents(repo, oid)?);
            }
        }
        Ok(history)
    }
}

/// The best common ancestors of `a` and `b`: those that are not an ancestor of another
/// common ancestor. The one with the newest commit comes first.
/// Cite: <https://git-scm.com/docs/git-merge-base>
pub fn merge_bases(repo: &Repository, a: &Oid, b: &Oid) -> Result<Vec<Oid>, RepoError> {
    if a == b {
        return Ok(vec![*a]);
    }
    let mut graph = Graph::default();
    let of_a = graph.history(repo, *a)?;
    if of_a.contains(b) {
        return Ok(vec![*b]);
    }
    let of_b = graph.history(repo, *b)?;
    if of_b.contains(a) {
        return Ok(vec![*a]);
    }
    let common: HashSet<Oid> = of_a.intersection(&of_b).copied().collect();
    let mut best = common.clone();
    // What is common has only common ancestors, so looking at the parents is enough.
    for oid in &common {
        for parent in graph.parents(repo, *oid)? {
            best.remove(parent);
        }
    }
    let mut best: Vec<Oid> = best.into_iter().collect();
    best.sort_by_key(|oid| (Reverse(graph.0[oid].1), oid.to_hex()));
    Ok(best)
}

/// The first of [`merge_bases`], for a merge that works with a single base.
pub fn merge_base_oid(repo: &Repository, a: &Oid, b: &Oid) -> Result<Option<Oid>, RepoError> {
    Ok(merge_bases(repo, a, b)?.first().copied())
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

    /// A bare repository and commits with one parent list and one second each.
    fn commits(history: &[(&[usize], i64)]) -> (TempDir, Repository, Vec<Oid>) {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("objects")).unwrap();
        std::fs::create_dir_all(dir.path().join("refs/heads")).unwrap();
        std::fs::write(dir.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let mut repo = Repository::open(dir.path()).unwrap();
        let mut put = |kind, payload| {
            let object = RawObject { kind, payload };
            repo.store_mut().put(ObjectFormat::Sha1, &object).unwrap()
        };
        let tree = put(ObjectKind::Tree, Vec::new());
        let mut oids: Vec<Oid> = Vec::new();
        for (parents, second) in history {
            let who = Signature {
                name: "Test".into(),
                email: "test@example.com".into(),
                timestamp: *second,
                timezone: "+0000".into(),
            };
            let commit = Commit {
                tree,
                parents: parents.iter().map(|&at| oids[at]).collect(),
                author: who.clone(),
                committer: who,
                gpgsig: None,
                message: format!("{}\n", oids.len()),
            };
            oids.push(put(ObjectKind::Commit, commit.encode().unwrap()));
        }
        (dir, repo, oids)
    }

    #[test]
    fn a_merge_base_is_no_ancestor_of_another_one() {
        // 0 - 1 - 4 (merges 2)    3 follows 1, 2 follows 0. Times say nothing here.
        let (_dir, repo, c) = commits(&[(&[], 9), (&[0], 5), (&[0], 7), (&[1], 1), (&[1, 2], 2)]);
        for (a, b, base) in [
            (3, 4, 1),
            (4, 3, 1),
            (2, 3, 0),
            (3, 3, 3),
            (0, 4, 0),
            (4, 2, 2),
        ] {
            let bases = merge_bases(&repo, &c[a], &c[b]).unwrap();
            assert_eq!(bases, [c[base]], "{a} and {b}");
            assert_eq!(merge_base_oid(&repo, &c[a], &c[b]).unwrap(), Some(c[base]));
        }
    }

    #[test]
    fn the_newest_of_several_merge_bases_comes_first() {
        // 3 and 4 both merge 1 and 2; 5 has no parent.
        let (_dir, repo, c) = commits(&[
            (&[], 1),
            (&[0], 3),
            (&[0], 2),
            (&[1, 2], 4),
            (&[2, 1], 5),
            (&[], 6),
        ]);
        for (a, b) in [(3, 4), (4, 3)] {
            assert_eq!(merge_bases(&repo, &c[a], &c[b]).unwrap(), [c[1], c[2]]);
        }
        assert!(merge_bases(&repo, &c[3], &c[5]).unwrap().is_empty());
        assert_eq!(merge_base_oid(&repo, &c[3], &c[5]).unwrap(), None);
    }
}
