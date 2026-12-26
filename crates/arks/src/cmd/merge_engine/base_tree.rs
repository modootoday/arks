//! The tree that a merge starts from.
//!
//! With several merge bases, that is the merge of all of them: "When there are more than
//! one common ancestors that can be used for 3-way merge, it creates a merged tree of the
//! common ancestors and uses that as the reference tree for the 3-way merge"
//! (<https://git-scm.com/docs/git-merge>, `recursive`).

use super::{MergeLabels, Side, WorkOp, load_commit, plan_trees, stage0};
use crate::cmd::merge_driver::MARKER;
use crate::cmd::merge_strategies::empty_tree;
use crate::error::CliResult;
use crate::write_tree::write_tree_from_index;
use arks_index::sort_entries;
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_repo::{CommitGraph, Repository};
use arks_store::ObjectStore;
use std::collections::{BTreeMap, HashMap};

/// The tree from which `ours` and `theirs` are merged, or `None` without a common ancestor.
/// Several merge bases are merged in memory first, which writes objects and nothing else.
pub(crate) fn merge_base_tree(
    repo: &mut Repository,
    ours: &Oid,
    theirs: &Oid,
) -> CliResult<Option<Oid>> {
    let mut known = Known::default();
    let bases = known
        .graph
        .merge_bases(repo, ours, std::slice::from_ref(theirs))?;
    known.tree_of_all(repo, bases, 1)
}

/// The base tree when the merge bases are given: one of them, or the merge of all.
pub(crate) fn tree_of_bases(repo: &mut Repository, bases: Vec<Oid>) -> CliResult<Option<Oid>> {
    Known::default().tree_of_all(repo, bases, 1)
}

/// What was read and merged on the way.
#[derive(Default)]
struct Known {
    graph: CommitGraph,
    trees: HashMap<(usize, Vec<Oid>), Oid>,
}

impl Known {
    /// The tree of a commit that would merge all of `commits`, none of which is an ancestor
    /// of another one. `depth` is 1 for the bases of the merge itself, 2 for the bases of
    /// those, and so on.
    fn tree_of_all(
        &mut self,
        repo: &mut Repository,
        mut commits: Vec<Oid>,
        depth: usize,
    ) -> CliResult<Option<Oid>> {
        let all = (depth, commits.clone());
        if let Some(tree) = self.trees.get(&all) {
            return Ok(Some(*tree));
        }
        // git 2.43.0 starts with the oldest one.
        commits.reverse();
        let Some(first) = commits.first() else {
            return Ok(None);
        };
        let mut tree = load_commit(repo, first)?.tree;
        for at in 1..commits.len() {
            let (before, next) = (&commits[..at], &commits[at]);
            let bases = self.graph.merge_bases(repo, next, before)?;
            let base = match self.tree_of_all(repo, bases, depth + 1)? {
                Some(base) => base,
                None => empty_tree(repo)?,
            };
            let theirs = load_commit(repo, next)?.tree;
            tree = merged_base(repo, &base, &tree, &theirs, depth)?;
        }
        self.trees.insert(all, tree);
        Ok(Some(tree))
    }
}

/// The merge of two merge bases. A conflict does not stop it: text keeps the markers, so
/// that it is like neither side, and for any other conflict the version of `base` stays. The
/// markers are two characters longer at each `depth`. A file with a new name on each side is
/// there under both. A
/// binary file that `base` does not have is empty, and a file in the place of a directory goes.
fn merged_base(
    repo: &mut Repository,
    base: &Oid,
    ours: &Oid,
    theirs: &Oid,
    depth: usize,
) -> CliResult<Oid> {
    let labels = MergeLabels {
        ours: "Temporary merge branch 1".into(),
        base: "merged common ancestors".into(),
        theirs: "Temporary merge branch 2".into(),
        marker: MARKER + 2 * depth,
        ..MergeLabels::default()
    };
    let plan = plan_trees(repo, base, ours, theirs, &labels)?;
    let format = repo.object_format();
    let mut store = |bytes| {
        repo.store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, bytes))
    };
    for text in plan.made.into_values() {
        store(text)?;
    }
    // The entries of each path by stage. The version of `base` is used last.
    let mut files: BTreeMap<String, Side> = BTreeMap::new();
    let mut versions: BTreeMap<String, [Option<Side>; 4]> = BTreeMap::new();
    for entry in &plan.entries {
        let (mode, oid) = (entry.mode, entry.oid);
        versions.entry(entry.path.clone()).or_default()[usize::from(entry.stage())] =
            Some(Side { mode, oid });
    }
    for op in plan.ops {
        match op {
            WorkOp::Merged { bytes, .. } => drop(store(bytes)?),
            WorkOp::ConflictText { path, bytes, mode } => {
                let merged = store(bytes)?;
                let [_, original, ours, theirs] = &versions[&path];
                let is = |side: &Option<Side>| side.as_ref().is_some_and(|s| s.oid == merged);
                // Not merged line by line: it is our version as it was.
                let oid = match original {
                    _ if !is(ours) || is(theirs) => merged,
                    Some(original) => original.oid,
                    None => store(Vec::new())?,
                };
                files.insert(path, Side { mode, oid });
            }
            WorkOp::Write { .. } | WorkOp::Remove(_) | WorkOp::Conflict { .. } => {}
        }
    }
    for (path, [merged, original, ours, theirs]) in versions {
        let side = match (ours, theirs) {
            // The name that one side gave to a file which the other side renamed too, and the
            // name it had before.
            (Some(side), None) | (None, Some(side)) if original.is_none() => Some(side),
            // Both have the same file at that name.
            (Some(ours), Some(theirs)) if original.is_none() && ours == theirs => Some(ours),
            (None, None) if merged.is_none() => None,
            _ => merged.or(original),
        };
        if let Some(side) = side {
            files.entry(path).or_insert(side);
        }
    }
    let is_directory = |path: &str| {
        let below = format!("{path}/");
        let next = files.range(below.clone()..).next();
        next.is_some_and(|(next, _)| next.starts_with(&below))
    };
    let mut entries: Vec<_> = files
        .iter()
        .filter(|(path, _)| !is_directory(path))
        .map(|(path, side)| stage0(path, side))
        .collect();
    sort_entries(&mut entries);
    if entries.is_empty() {
        return empty_tree(repo);
    }
    write_tree_from_index(repo.store_mut(), &entries, format)
}
