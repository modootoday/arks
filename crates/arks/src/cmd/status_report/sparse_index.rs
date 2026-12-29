//! `HEAD` against an index that keeps whole directories outside the sparse checkout as one entry.

use super::MAX_TREE_DEPTH;
use crate::cmd::shared::commit_tree_fast;
use crate::error::{CliError, CliResult};
use arks_object::{ObjectKind, Tree, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::BTreeMap;

enum IdxChild<'a> {
    File(&'a arks_index::IndexEntry),
    SparseDir(&'a arks_index::IndexEntry),
    Dir(&'a [&'a arks_index::IndexEntry]),
}

fn read_tree_children(
    repo: &Repository,
    tree_oid: &Oid,
) -> CliResult<Vec<(TreeMode, String, Oid)>> {
    let obj = repo.store().get_shared(tree_oid)?;
    if obj.kind != ObjectKind::Tree {
        return Err(CliError::Msg(format!("{}: not a tree", tree_oid.to_hex())));
    }
    let mut out = Vec::new();
    Tree::visit_raw(&obj.payload, repo.oid_kind(), |mode, raw_name, oid| {
        if let Ok(name) = std::str::from_utf8(raw_name) {
            out.push((mode, name.to_owned(), oid));
        }
    })?;
    Ok(out)
}

fn emit_tree_blobs(
    repo: &Repository,
    tree_oid: &Oid,
    prefix: &str,
    code: char,
    staged: &mut BTreeMap<String, char>,
    depth: usize,
) -> CliResult<()> {
    if depth >= MAX_TREE_DEPTH {
        return Err(CliError::Msg(
            "tree comparison exceeded maximum depth".into(),
        ));
    }
    for (mode, name, oid) in read_tree_children(repo, tree_oid)? {
        let full = format!("{prefix}{name}");
        if mode.is_tree() {
            emit_tree_blobs(repo, &oid, &format!("{full}/"), code, staged, depth + 1)?;
        } else {
            staged.insert(full, code);
        }
    }
    Ok(())
}

fn emit_index_slice_added(
    repo: &Repository,
    entries: &[&arks_index::IndexEntry],
    staged: &mut BTreeMap<String, char>,
    depth: usize,
) -> CliResult<()> {
    for &e in entries {
        if e.is_sparse_dir() {
            emit_tree_blobs(repo, &e.oid, &e.path, 'A', staged, depth)?;
        } else {
            staged.insert(e.path.clone(), 'A');
        }
    }
    Ok(())
}

fn diff_two_trees(
    repo: &Repository,
    head_tree: &Oid,
    idx_tree: &Oid,
    prefix: &str,
    staged: &mut BTreeMap<String, char>,
    depth: usize,
) -> CliResult<()> {
    if head_tree == idx_tree {
        return Ok(());
    }
    if depth >= MAX_TREE_DEPTH {
        return Err(CliError::Msg(
            "tree comparison exceeded maximum depth".into(),
        ));
    }
    let mut idx_map: BTreeMap<String, (TreeMode, Oid)> = read_tree_children(repo, idx_tree)?
        .into_iter()
        .map(|(m, n, o)| (n, (m, o)))
        .collect();
    for (h_mode, h_name, h_oid) in read_tree_children(repo, head_tree)? {
        let full = format!("{prefix}{h_name}");
        match (h_mode.is_tree(), idx_map.remove(&h_name)) {
            (true, Some((i_mode, i_oid))) if i_mode.is_tree() => {
                if h_oid != i_oid {
                    diff_two_trees(repo, &h_oid, &i_oid, &format!("{full}/"), staged, depth + 1)?;
                }
            }
            (true, Some((_, _))) => {
                emit_tree_blobs(repo, &h_oid, &format!("{full}/"), 'D', staged, depth + 1)?;
                staged.insert(full, 'A');
            }
            (true, None) => {
                emit_tree_blobs(repo, &h_oid, &format!("{full}/"), 'D', staged, depth + 1)?;
            }
            (false, Some((i_mode, i_oid))) if i_mode.is_tree() => {
                staged.insert(full.clone(), 'D');
                emit_tree_blobs(repo, &i_oid, &format!("{full}/"), 'A', staged, depth + 1)?;
            }
            (false, Some((i_mode, i_oid))) => {
                if h_oid != i_oid || h_mode != i_mode {
                    staged.insert(full, 'M');
                }
            }
            (false, None) => {
                staged.insert(full, 'D');
            }
        }
    }
    for (i_name, (i_mode, i_oid)) in idx_map {
        let full = format!("{prefix}{i_name}");
        if i_mode.is_tree() {
            emit_tree_blobs(repo, &i_oid, &format!("{full}/"), 'A', staged, depth + 1)?;
        } else {
            staged.insert(full, 'A');
        }
    }
    Ok(())
}

fn diff_tree_vs_index_dir(
    repo: &Repository,
    head_tree_oid: &Oid,
    prefix: &str,
    idx_entries: &[&arks_index::IndexEntry],
    staged: &mut BTreeMap<String, char>,
    depth: usize,
) -> CliResult<()> {
    if depth >= MAX_TREE_DEPTH {
        return Err(CliError::Msg(
            "tree comparison exceeded maximum depth".into(),
        ));
    }
    let mut idx_children: BTreeMap<&str, IdxChild<'_>> = BTreeMap::new();
    let mut i = 0usize;
    while i < idx_entries.len() {
        let e = idx_entries[i];
        let rel = e.path.strip_prefix(prefix).unwrap_or(e.path.as_str());
        if e.is_sparse_dir() {
            let trimmed = rel.trim_end_matches('/');
            if let Some((dir_name, _rest)) = trimmed.split_once('/') {
                let child_prefix = format!("{prefix}{dir_name}/");
                let mut end = i + 1;
                while end < idx_entries.len() && idx_entries[end].path.starts_with(&child_prefix) {
                    end += 1;
                }
                idx_children.insert(dir_name, IdxChild::Dir(&idx_entries[i..end]));
                i = end;
            } else {
                idx_children.insert(trimmed, IdxChild::SparseDir(e));
                i += 1;
            }
            continue;
        }
        if let Some((dir_name, _rest)) = rel.split_once('/') {
            let child_prefix = format!("{prefix}{dir_name}/");
            let mut end = i + 1;
            while end < idx_entries.len() && idx_entries[end].path.starts_with(&child_prefix) {
                end += 1;
            }
            idx_children.insert(dir_name, IdxChild::Dir(&idx_entries[i..end]));
            i = end;
        } else {
            idx_children.insert(rel, IdxChild::File(e));
            i += 1;
        }
    }

    for (h_mode, h_name, h_oid) in read_tree_children(repo, head_tree_oid)? {
        let full = format!("{prefix}{h_name}");
        match (h_mode.is_tree(), idx_children.remove(h_name.as_str())) {
            (true, Some(IdxChild::SparseDir(e))) => {
                // O(1) short-circuit when sparse-directory OID equals HEAD subtree OID.
                if e.oid != h_oid {
                    diff_two_trees(repo, &h_oid, &e.oid, &format!("{full}/"), staged, depth + 1)?;
                }
            }
            (true, Some(IdxChild::Dir(sub_slice))) => {
                diff_tree_vs_index_dir(
                    repo,
                    &h_oid,
                    &format!("{full}/"),
                    sub_slice,
                    staged,
                    depth + 1,
                )?;
            }
            (true, Some(IdxChild::File(_))) => {
                emit_tree_blobs(repo, &h_oid, &format!("{full}/"), 'D', staged, depth + 1)?;
                staged.insert(full, 'A');
            }
            (true, None) => {
                emit_tree_blobs(repo, &h_oid, &format!("{full}/"), 'D', staged, depth + 1)?;
            }
            (false, Some(IdxChild::File(e))) => {
                if h_oid != e.oid || TreeMode::from_index_mode(e.mode).ok() != Some(h_mode) {
                    staged.insert(full, 'M');
                }
            }
            (false, Some(IdxChild::SparseDir(e))) => {
                staged.insert(full, 'D');
                emit_tree_blobs(repo, &e.oid, &e.path, 'A', staged, depth + 1)?;
            }
            (false, Some(IdxChild::Dir(sub_slice))) => {
                staged.insert(full, 'D');
                emit_index_slice_added(repo, sub_slice, staged, depth + 1)?;
            }
            (false, None) => {
                staged.insert(full, 'D');
            }
        }
    }

    for (_, child) in idx_children {
        match child {
            IdxChild::File(e) => {
                staged.insert(e.path.clone(), 'A');
            }
            IdxChild::SparseDir(e) => {
                emit_tree_blobs(repo, &e.oid, &e.path, 'A', staged, depth + 1)?;
            }
            IdxChild::Dir(sub_slice) => {
                emit_index_slice_added(repo, sub_slice, staged, depth + 1)?;
            }
        }
    }
    Ok(())
}

pub(super) fn diff_head_vs_sparse_index(
    repo: &Repository,
    head_oid: Option<&Oid>,
    entries: &[arks_index::IndexEntry],
    staged: &mut BTreeMap<String, char>,
) -> CliResult<()> {
    let stage0: Vec<&arks_index::IndexEntry> = entries.iter().filter(|e| e.stage() == 0).collect();
    let Some(h) = head_oid else {
        return emit_index_slice_added(repo, &stage0, staged, 0);
    };
    let head_tree = commit_tree_fast(repo, h)?;
    diff_tree_vs_index_dir(repo, &head_tree, "", &stage0, staged, 0)
}
