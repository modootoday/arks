//! The tree that a merge starts from.
//!
//! With several merge bases, that is the merge of all of them: "When there are more than
//! one common ancestors that can be used for 3-way merge, it creates a merged tree of the
//! common ancestors and uses that as the reference tree for the 3-way merge"
//! (<https://git-scm.com/docs/git-merge>, `recursive`).

use super::{MergeLabels, Side, WorkOp, load_commit, plan_trees, stage0};
use crate::cmd::merge_driver::{merge_content, merge_mode};
use crate::cmd::merge_strategies::empty_tree;
use crate::error::CliResult;
use crate::write_tree::write_tree_from_index;
use arks_index::sort_entries;
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_repo::{CommitGraph, Repository};
use arks_store::ObjectStore;
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
    known.tree_of_all(repo, bases)
}

/// The base tree when the merge bases are given: one of them, or the merge of all.
pub(crate) fn tree_of_bases(repo: &mut Repository, bases: Vec<Oid>) -> CliResult<Option<Oid>> {
    Known::default().tree_of_all(repo, bases)
}

/// What was read and merged on the way.
#[derive(Default)]
struct Known {
    graph: CommitGraph,
    trees: HashMap<Vec<Oid>, Oid>,
}

impl Known {
    /// The tree of a commit that would merge all of `commits`, none of which is an ancestor
    /// of another one.
    fn tree_of_all(
        &mut self,
        repo: &mut Repository,
        mut commits: Vec<Oid>,
    ) -> CliResult<Option<Oid>> {
        if let Some(tree) = self.trees.get(&commits) {
            return Ok(Some(*tree));
        }
        let all = commits.clone();
        // git 2.43.0 starts with the oldest one.
        commits.reverse();
        let Some(first) = commits.first() else {
            return Ok(None);
        };
        let mut tree = load_commit(repo, first)?.tree;
        for at in 1..commits.len() {
            let (before, next) = (&commits[..at], &commits[at]);
            let bases = self.graph.merge_bases(repo, next, before)?;
            let base = match self.tree_of_all(repo, bases)? {
                Some(base) => base,
                None => empty_tree(repo)?,
            };
            let theirs = load_commit(repo, next)?.tree;
            tree = merged_base(repo, &base, &tree, &theirs)?;
        }
        self.trees.insert(all, tree);
        Ok(Some(tree))
    }
}

/// The merge of two merge bases. A conflict does not stop it: text keeps the markers, so
/// that it is like neither side, and for any other conflict the version of `base` stays. A
/// binary file that `base` does not have is empty, and a file in the place of a directory goes.
/// A file with a new name on each side is there under both, with the changes of both.
fn merged_base(repo: &mut Repository, base: &Oid, ours: &Oid, theirs: &Oid) -> CliResult<Oid> {
    let labels = MergeLabels {
        ours: "Temporary merge branch 1".into(),
        base: "merged common ancestors".into(),
        theirs: "Temporary merge branch 2".into(),
        ..MergeLabels::default()
    };
    let plan = plan_trees(repo, base, ours, theirs, &labels)?;
    // The entries of each path by stage. The version of `base` is used last.
    let mut files: BTreeMap<String, Side> = BTreeMap::new();
    let mut versions: BTreeMap<String, [Option<Side>; 4]> = BTreeMap::new();
    for entry in &plan.entries {
        let (mode, oid) = (entry.mode, entry.oid);
        versions.entry(entry.path.clone()).or_default()[usize::from(entry.stage())] =
            Some(Side { mode, oid });
    }
    let renamed = files_renamed_twice(repo, &plan.renamed_twice, &versions, &labels)?;
    let format = repo.object_format();
    let mut store = |bytes| {
        repo.store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, bytes))
    };
    for (path, bytes, mode) in renamed {
        let oid = store(bytes)?;
        files.insert(path, Side { mode, oid });
    }
    let old_names: BTreeSet<_> = plan.renamed_twice.iter().map(|names| &names[0]).collect();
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
                files.entry(path).or_insert(Side { mode, oid });
            }
            WorkOp::Write { .. } | WorkOp::Remove(_) | WorkOp::Conflict { .. } => {}
        }
    }
    for (path, [merged, original, ours, theirs]) in versions {
        if original.is_some() && old_names.contains(&path) {
            continue;
        }
        let side = merged.or(original);
        // Without a version of `base`, one side alone is the new name of a renamed file.
        if let Some(side) = side.or(ours.xor(theirs)) {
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

/// The files that got a new name on each side: name, content and mode for both names. A file
/// that the other side has at such a name is merged with it, as a file that both added.
fn files_renamed_twice(
    repo: &Repository,
    renamed: &[[String; 3]],
    versions: &BTreeMap<String, [Option<Side>; 4]>,
    labels: &MergeLabels,
) -> CliResult<Vec<(String, Vec<u8>, u32)>> {
    // Stage 0 is a version that both sides have.
    let version = |path: &str, stage: usize| {
        let sides = versions.get(path)?;
        sides[stage].as_ref().or(sides[0].as_ref())
    };
    let is_text = |side: &&Side| side.mode & 0o170000 == 0o100000;
    let read = |side: &Side| -> CliResult<Vec<u8>> { Ok(repo.get_object(&side.oid)?.payload) };
    let merge = |path: &str, base: Option<&[u8]>, ours: &[u8], theirs: &[u8]| {
        let merged = merge_content(repo, path, base, ours, theirs, labels)?;
        CliResult::Ok(match merged.binary && merged.conflict {
            true => base.unwrap_or_default().to_vec(),
            false => merged.bytes,
        })
    };
    let mut files = Vec::new();
    for [old, our_name, their_name] in renamed {
        let (Some(base), Some(ours), Some(theirs)) = (
            version(old, 1).filter(is_text),
            version(our_name, 2).filter(is_text),
            version(their_name, 3).filter(is_text),
        ) else {
            continue;
        };
        let (before, x, y) = (read(base)?, read(ours)?, read(theirs)?);
        let bytes = merge(our_name, Some(&before), &x, &y)?;
        let mode = merge_mode(Some(base.mode), ours.mode, theirs.mode);
        for (name, other) in [
            (our_name, version(our_name, 3)),
            (their_name, version(their_name, 2)),
        ] {
            let bytes = match other {
                None => bytes.clone(),
                Some(file) if !is_text(&file) => continue,
                Some(file) if name == our_name => merge(name, None, &bytes, &read(file)?)?,
                Some(file) => merge(name, None, &read(file)?, &bytes)?,
            };
            files.push((name.clone(), bytes, mode));
        }
    }
    Ok(files)
}
