//! Merge of whole paths, for a forge that merges without a work tree.
//!
//! A path that one side changed takes that side; a path that both sides changed in
//! different ways is a conflict. Lines are not merged, so the result is never a guess.
//! Cite: <https://git-scm.com/docs/git-read-tree> (3-way merge).
//! Ownership: Ring 4 repo facade; no CLI porcelain.

use crate::ancestry::merge_bases;
use crate::{RepoError, Repository};
use arks_object::{Commit, ObjectKind, Tree, TreeMode};
use arks_oid::Oid;
use std::collections::{BTreeMap, BTreeSet};

/// The files, links and submodules of a tree by path, each with its mode.
pub type PathEntries = BTreeMap<String, (TreeMode, Oid)>;

/// The entries of the tree of a commit.
pub fn commit_entries(repo: &Repository, commit: &Oid) -> Result<PathEntries, RepoError> {
    let object = repo.get_object(commit)?;
    if object.kind != ObjectKind::Commit {
        return Err(RepoError::Io(format!(
            "{} is not a commit",
            commit.to_hex()
        )));
    }
    let commit = Commit::decode(&object.payload).map_err(RepoError::Object)?;
    let mut entries = PathEntries::new();
    add_entries(repo, &commit.tree, "", &mut entries)?;
    Ok(entries)
}

fn add_entries(
    repo: &Repository,
    tree: &Oid,
    prefix: &str,
    entries: &mut PathEntries,
) -> Result<(), RepoError> {
    let object = repo.get_object(tree)?;
    let tree = Tree::decode(&object.payload, tree.kind()).map_err(RepoError::Object)?;
    for entry in tree.entries {
        let path = format!("{prefix}{}", entry.name);
        if entry.mode.is_tree() {
            add_entries(repo, &entry.oid, &format!("{path}/"), entries)?;
        } else {
            entries.insert(path, (entry.mode, entry.oid));
        }
    }
    Ok(())
}

/// Why two commits are not merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathMergeStop {
    /// These paths are in conflict.
    Conflicts(Vec<String>),
    /// The commits have no common ancestor.
    Unrelated,
}

impl std::fmt::Display for PathMergeStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflicts(paths) => write!(f, "conflict in {}", paths.join(", ")),
            Self::Unrelated => f.write_str("refusing to merge unrelated histories"),
        }
    }
}

/// The merge of two commits. The merge bases are looked up here.
pub fn merge_commit_paths(
    repo: &Repository,
    ours: &Oid,
    theirs: &Oid,
) -> Result<Result<PathEntries, PathMergeStop>, RepoError> {
    let bases = merge_bases(repo, ours, theirs)?;
    if bases.is_empty() {
        return Ok(Err(PathMergeStop::Unrelated));
    }
    let bases = bases.iter().map(|base| commit_entries(repo, base));
    let bases = bases.collect::<Result<Vec<_>, _>>()?;
    let ours = commit_entries(repo, ours)?;
    let theirs = commit_entries(repo, theirs)?;
    Ok(merge_paths(&bases, &ours, &theirs).map_err(PathMergeStop::Conflicts))
}

/// The merge of two trees, or the paths in conflict. A path that is not the same in all of
/// `bases` has no common version: it is a conflict unless both sides agree on it.
pub fn merge_paths(
    bases: &[PathEntries],
    ours: &PathEntries,
    theirs: &PathEntries,
) -> Result<PathEntries, Vec<String>> {
    let trees = bases.iter().chain([ours, theirs]);
    let paths: BTreeSet<&String> = trees.flat_map(BTreeMap::keys).collect();
    let mut merged = PathEntries::new();
    let mut conflicts = BTreeSet::new();
    for path in paths {
        let mut versions = bases.iter().map(|base| base.get(path));
        let base = versions.next().flatten();
        let one_base = versions.all(|version| version == base);
        let (ours, theirs) = (ours.get(path), theirs.get(path));
        let entry = match one_base {
            true => merge_entry(base, ours, theirs),
            false => (ours == theirs).then_some(ours.copied()),
        };
        match entry {
            Some(Some(entry)) => drop(merged.insert(path.clone(), entry)),
            Some(None) => {}
            None => drop(conflicts.insert(path.clone())),
        }
    }
    // A file of one side and a directory of the other cannot both be there.
    for path in merged.keys() {
        for (at, _) in path.match_indices('/') {
            if merged.contains_key(&path[..at]) {
                conflicts.insert(path[..at].to_owned());
            }
        }
    }
    match conflicts.is_empty() {
        true => Ok(merged),
        false => Err(conflicts.into_iter().collect()),
    }
}

/// The merged entry, `Some(None)` when it is deleted, or `None` for a conflict.
fn merge_entry(
    base: Option<&(TreeMode, Oid)>,
    ours: Option<&(TreeMode, Oid)>,
    theirs: Option<&(TreeMode, Oid)>,
) -> Option<Option<(TreeMode, Oid)>> {
    if let Some(entry) = merge_value(base, ours, theirs) {
        return Some(entry.copied());
    }
    // One side can change the content and the other the executable bit.
    let (base, ours, theirs) = (base?, ours?, theirs?);
    let is_file =
        |entry: &&(TreeMode, Oid)| matches!(entry.0, TreeMode::File | TreeMode::Executable);
    if ![base, ours, theirs].iter().all(is_file) {
        return None;
    }
    let mode = merge_value(base.0, ours.0, theirs.0)?;
    let oid = merge_value(base.1, ours.1, theirs.1)?;
    Some(Some((mode, oid)))
}

/// The side that changed, or `None` when both changed in different ways.
fn merge_value<T: PartialEq>(base: T, ours: T, theirs: T) -> Option<T> {
    if ours == theirs || theirs == base {
        Some(ours)
    } else if ours == base {
        Some(theirs)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TreeMode::{Executable, File, Gitlink, Symlink};

    fn oid(n: u8) -> Oid {
        Oid::from_hex(&format!("{n:02x}").repeat(20)).unwrap()
    }

    fn tree(entries: &[(&str, TreeMode, u8)]) -> PathEntries {
        let entries = entries.iter();
        entries
            .map(|(path, mode, n)| (path.to_string(), (*mode, oid(*n))))
            .collect()
    }

    fn conflicts(bases: &[PathEntries], ours: &PathEntries, theirs: &PathEntries) -> Vec<String> {
        merge_paths(bases, ours, theirs).unwrap_err()
    }

    #[test]
    fn the_side_that_changed_wins_and_modes_stay() {
        let base = tree(&[
            ("d", File, 1),
            ("l", Symlink, 2),
            ("s", Gitlink, 3),
            ("x", Executable, 4),
        ]);
        let ours = tree(&[("l", Symlink, 5), ("s", Gitlink, 3), ("x", File, 4)]);
        let theirs = tree(&[
            ("d", File, 1),
            ("l", Symlink, 2),
            ("s", Gitlink, 6),
            ("x", Executable, 7),
        ]);
        let merged = tree(&[("l", Symlink, 5), ("s", Gitlink, 6), ("x", File, 7)]);
        let bases = [base];
        assert_eq!(merge_paths(&bases, &ours, &theirs).unwrap(), merged);
        assert_eq!(merge_paths(&bases, &theirs, &ours).unwrap(), merged);
    }

    #[test]
    fn different_changes_of_one_path_are_a_conflict() {
        let bases = [tree(&[("f", File, 1), ("l", Symlink, 1)])];
        let ours = tree(&[("f", File, 2), ("l", File, 1)]);
        let theirs = tree(&[("f", File, 3), ("l", Symlink, 2)]);
        assert_eq!(conflicts(&bases, &ours, &theirs), ["f", "l"]);
        assert_eq!(conflicts(&bases, &ours, &tree(&[])), ["f", "l"]);
        // Without a common ancestor.
        assert_eq!(conflicts(&[], &ours, &theirs), ["f", "l"]);
    }

    #[test]
    fn a_file_and_a_directory_of_one_name_are_a_conflict() {
        let ours = tree(&[("a/b", File, 1)]);
        let theirs = tree(&[("a/b/c", File, 1), ("z", File, 1)]);
        assert_eq!(conflicts(&[tree(&[])], &ours, &theirs), ["a/b"]);
    }

    #[test]
    fn merge_bases_that_differ_are_not_guessed() {
        let bases = [tree(&[("f", File, 1)]), tree(&[("f", File, 2)])];
        let (one, two) = (&bases[0], &bases[1]);
        assert_eq!(conflicts(&bases, one, two), ["f"]);
        assert_eq!(conflicts(&bases, two, one), ["f"]);
        assert_eq!(&merge_paths(&bases, one, one).unwrap(), one);
    }
}
