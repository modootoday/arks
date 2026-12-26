//! Build a Git tree object (and optional `TREE` cache-tree) from a flat index.

use crate::error::{CliError, CliResult};
use arks_index::{CacheTree, IndexEntry};
use arks_object::{ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::{FilesystemGitStore, ObjectFormat, ObjectStore};
use std::collections::BTreeMap;

pub fn write_tree_from_index(
    store: &mut FilesystemGitStore,
    entries: &[IndexEntry],
    format: ObjectFormat,
) -> CliResult<Oid> {
    let (oid, _) = write_tree_and_cache_tree(store, entries, format)?;
    Ok(oid)
}

/// Write Git tree objects for all stage-0 entries and return `(root_tree_oid, CacheTree)`.
pub fn write_tree_and_cache_tree(
    store: &mut FilesystemGitStore,
    entries: &[IndexEntry],
    format: ObjectFormat,
) -> CliResult<(Oid, CacheTree)> {
    let staged: Vec<&IndexEntry> = entries.iter().filter(|e| e.stage() == 0).collect();
    write_tree_level(store, &staged, "", "", format, &mut Contents::NotLookedAt)
}

/// As [`write_tree_and_cache_tree`], and the first file whose content the store does not have, in
/// the words of git. Then the trees above it are not written. The files of a tree that is there
/// already are not looked at again, and in a partial clone the other side may have the content.
///
/// Cite: <https://git-scm.com/docs/git-write-tree#Documentation/git-write-tree.txt---missing-ok>.
pub fn write_tree_of_known_files(
    repo: &mut Repository,
    entries: &[IndexEntry],
) -> CliResult<(Oid, CacheTree, Option<String>)> {
    let staged: Vec<&IndexEntry> = entries.iter().filter(|e| e.stage() == 0).collect();
    let mut contents = match crate::cmd::backfill::is_partial_clone(repo) {
        true => Contents::NotLookedAt,
        false => Contents::AllThere,
    };
    let format = repo.object_format();
    let store = repo.store_mut();
    let (oid, cache_tree) = write_tree_level(store, &staged, "", "", format, &mut contents)?;
    let missing = match contents {
        Contents::Missing(what) => Some(what),
        Contents::AllThere | Contents::NotLookedAt => None,
    };
    Ok((oid, cache_tree, missing))
}

/// Whether the store has the content of the files so far.
enum Contents {
    NotLookedAt,
    AllThere,
    Missing(String),
}

impl Contents {
    /// Look at the `files` of the tree `oid`; whether the tree may be written.
    fn look_at(
        &mut self,
        store: &FilesystemGitStore,
        files: &BTreeMap<&str, &IndexEntry>,
        oid: &Oid,
    ) -> CliResult<bool> {
        match self {
            Self::NotLookedAt => return Ok(true),
            Self::Missing(_) => return Ok(false),
            Self::AllThere if store.exists(oid)? => return Ok(true),
            Self::AllThere => {}
        }
        for e in files.values() {
            if TreeMode::from_index_mode(e.mode)? != TreeMode::Gitlink && !store.exists(&e.oid)? {
                let (oid, path) = (e.oid.to_hex(), &e.path);
                *self = Self::Missing(format!("invalid object {:06o} {oid} for '{path}'", e.mode));
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn write_tree_level(
    store: &mut FilesystemGitStore,
    entries: &[&IndexEntry],
    name: &str,
    prefix: &str,
    format: ObjectFormat,
    contents: &mut Contents,
) -> CliResult<(Oid, CacheTree)> {
    let mut files: BTreeMap<&str, &IndexEntry> = BTreeMap::new();
    let mut dirs: BTreeMap<&str, Vec<&IndexEntry>> = BTreeMap::new();

    for &e in entries {
        let rel = if prefix.is_empty() {
            e.path.as_str()
        } else {
            e.path
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('/'))
                .ok_or_else(|| CliError::Msg(format!("index path {} not under {prefix}", e.path)))?
        };
        if let Some((dir_name, _rest)) = rel.split_once('/') {
            dirs.entry(dir_name).or_default().push(e);
        } else {
            files.insert(rel, e);
        }
    }

    let mut tree_entries = Vec::with_capacity(files.len() + dirs.len());
    for (fname, ent) in &files {
        let mode = TreeMode::from_index_mode(ent.mode)?;
        tree_entries.push(TreeEntry {
            mode,
            name: (*fname).to_owned(),
            oid: ent.oid,
        });
    }
    let mut subtrees = Vec::with_capacity(dirs.len());
    let mut total_count = files.len() as i64;
    for (dname, children) in dirs {
        let child_prefix = if prefix.is_empty() {
            dname.to_owned()
        } else {
            format!("{prefix}/{dname}")
        };
        let (oid, child_ct) =
            write_tree_level(store, &children, dname, &child_prefix, format, contents)?;
        total_count += child_ct.entry_count;
        subtrees.push(child_ct);
        tree_entries.push(TreeEntry {
            mode: TreeMode::Tree,
            name: dname.to_owned(),
            oid,
        });
    }

    let tree = Tree::new(tree_entries)?;
    let obj = RawObject::new(ObjectKind::Tree, tree.encode()?);
    let mut oid = obj.oid(format)?;
    if contents.look_at(store, &files, &oid)? {
        oid = store.put(format, &obj)?;
    }
    Ok((
        oid,
        CacheTree {
            name: name.to_owned(),
            entry_count: total_count,
            oid: Some(oid),
            subtrees,
        },
    ))
}

/// Build a valid [`CacheTree`] directly from an existing Git tree object (used when
/// resetting/switching the index cleanly to a target tree).
pub fn build_cache_tree_from_tree(
    repo: &Repository,
    tree_oid: &Oid,
    name: String,
) -> CliResult<CacheTree> {
    let obj = repo.store().get_shared(tree_oid)?;
    if obj.kind != ObjectKind::Tree {
        return Err(CliError::Msg(format!("{}: not a tree", tree_oid.to_hex())));
    }
    let oid_kind = repo.oid_kind();
    let mut leaf_count = 0i64;
    let mut child_dirs: Vec<(String, Oid)> = Vec::new();
    Tree::visit_raw(&obj.payload, oid_kind, |mode, raw_name, oid| {
        if mode.is_tree() {
            if let Ok(s) = std::str::from_utf8(raw_name) {
                child_dirs.push((s.to_owned(), oid));
            }
        } else {
            leaf_count += 1;
        }
    })?;
    let mut subtrees = Vec::with_capacity(child_dirs.len());
    let mut total = leaf_count;
    for (dname, doid) in child_dirs {
        let child = build_cache_tree_from_tree(repo, &doid, dname)?;
        total += child.entry_count;
        subtrees.push(child);
    }
    Ok(CacheTree {
        name,
        entry_count: total,
        oid: Some(*tree_oid),
        subtrees,
    })
}
