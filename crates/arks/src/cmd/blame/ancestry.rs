//! Whether a parent has the same file, read without the whole commit and the whole tree.

use crate::cmd::shared::{parse_commit_header, parse_commit_parent};
use crate::cmd::tree_entry::tree_single_entry_bytes;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;

#[derive(Clone, Copy)]
pub(super) struct CommitHeaderFast {
    pub(super) tree: Oid,
    pub(super) first_parent: Option<Oid>,
    pub(super) parent_count: usize,
    pub(super) committer_ts: i64,
}

impl CommitHeaderFast {
    pub(super) fn parse(
        oid: &Oid,
        kind: arks_object::ObjectKind,
        payload: &[u8],
    ) -> CliResult<Self> {
        let mut first_parent: Option<Oid> = None;
        let mut parent_count = 0usize;
        let (tree, committer_ts) = parse_commit_header(oid, kind, payload, |text| {
            if parent_count == 0 {
                first_parent = Some(parse_commit_parent(text)?);
            }
            parent_count += 1;
            Ok(())
        })?;
        Ok(CommitHeaderFast {
            tree,
            first_parent,
            parent_count,
            committer_ts,
        })
    }
}

pub(super) enum ParentBlobProbe {
    Same,
    Different(Oid),
    Missing,
}

pub(super) fn split_path_components(path: &str) -> Vec<&[u8]> {
    path.split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .map(str::as_bytes)
        .collect()
}

pub(super) fn collect_path_trees(
    repo: &Repository,
    root_tree: Oid,
    parts: &[&[u8]],
) -> Option<Vec<Oid>> {
    if parts.is_empty() {
        return None;
    }
    let oid_kind = repo.oid_kind();
    let mut trees = Vec::with_capacity(parts.len());
    let mut cur = root_tree;
    for &comp in &parts[..parts.len() - 1] {
        trees.push(cur);
        let (mode, oid) = tree_single_entry_bytes(repo, &cur, oid_kind, comp)?;
        if !mode.is_tree() {
            return None;
        }
        cur = oid;
    }
    trees.push(cur);
    Some(trees)
}

pub(super) fn probe_parent_blob(
    repo: &Repository,
    p_tree: Oid,
    parts: &[&[u8]],
    tb: Oid,
    cur_trees: &mut [Oid],
    next_trees: &mut Vec<Oid>,
) -> ParentBlobProbe {
    let oid_kind = repo.oid_kind();
    let last = parts.len() - 1;
    next_trees.clear();
    let mut cur = p_tree;
    for level in 0..last {
        if cur == cur_trees[level] {
            cur_trees[..level].copy_from_slice(next_trees);
            return ParentBlobProbe::Same;
        }
        next_trees.push(cur);
        let Some((mode, oid)) = tree_single_entry_bytes(repo, &cur, oid_kind, parts[level]) else {
            return ParentBlobProbe::Missing;
        };
        if !mode.is_tree() {
            return ParentBlobProbe::Missing;
        }
        cur = oid;
    }
    if cur == cur_trees[last] {
        cur_trees[..last].copy_from_slice(next_trees);
        return ParentBlobProbe::Same;
    }
    let Some((mode, oid)) = tree_single_entry_bytes(repo, &cur, oid_kind, parts[last]) else {
        return ParentBlobProbe::Missing;
    };
    if mode.is_tree() || mode == arks_object::TreeMode::Gitlink {
        return ParentBlobProbe::Missing;
    }
    if oid == tb {
        cur_trees[..last].copy_from_slice(next_trees);
        cur_trees[last] = cur;
        ParentBlobProbe::Same
    } else {
        ParentBlobProbe::Different(oid)
    }
}
