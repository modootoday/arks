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
    let mut sparse_dirs: BTreeMap<&str, &IndexEntry> = BTreeMap::new();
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
        if e.is_sparse_dir() {
            let trimmed = rel.trim_end_matches('/');
            if trimmed.is_empty() {
                return Err(CliError::Msg(format!(
                    "invalid sparse-directory index entry {}",
                    e.path
                )));
            }
            if let Some((dir_name, _rest)) = trimmed.split_once('/') {
                dirs.entry(dir_name).or_default().push(e);
            } else {
                sparse_dirs.insert(trimmed, e);
            }
            continue;
        }
        if let Some((dir_name, _rest)) = rel.split_once('/') {
            dirs.entry(dir_name).or_default().push(e);
        } else {
            files.insert(rel, e);
        }
    }

    let mut tree_entries = Vec::with_capacity(files.len() + sparse_dirs.len() + dirs.len());
    for (fname, ent) in &files {
        let mode = TreeMode::from_index_mode(ent.mode)?;
        tree_entries.push(TreeEntry {
            mode,
            name: (*fname).to_owned(),
            oid: ent.oid,
        });
    }
    let mut subtrees = Vec::with_capacity(sparse_dirs.len() + dirs.len());
    let mut total_count = files.len() as i64;
    for (dname, ent) in &sparse_dirs {
        if dirs.contains_key(dname) {
            return Err(CliError::Msg(format!(
                "sparse-directory entry {} coexists with child entries",
                ent.path
            )));
        }
        // Stock Git cache-tree.c counts each sparse-directory entry as 1 covered index entry
        // and records a leaf CacheTree node carrying the existing subtree OID without ODB reads.
        total_count += 1;
        subtrees.push(CacheTree {
            name: (*dname).to_owned(),
            entry_count: 1,
            oid: Some(ent.oid),
            subtrees: Vec::new(),
        });
        tree_entries.push(TreeEntry {
            mode: TreeMode::Tree,
            name: (*dname).to_owned(),
            oid: ent.oid,
        });
    }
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
    subtrees.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));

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

#[cfg(test)]
mod tests {
    use super::*;
    use arks_oid::OidKind;

    fn file_entry(path: &str, oid: Oid) -> IndexEntry {
        IndexEntry {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode: 0o100644,
            uid: 0,
            gid: 0,
            size: 0,
            oid,
            flags: (path.len().min(0x0fff)) as u16,
            flags_extended: None,
            path: path.to_owned(),
        }
    }

    #[test]
    fn sparse_dirs_match_full_tree_and_cache_tree_counts() {
        let dir = tempfile::tempdir().unwrap();
        let objects = dir.path().join("objects");
        std::fs::create_dir_all(&objects).unwrap();
        let mut store = FilesystemGitStore::open(&objects);

        let b1 = store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"root".to_vec()),
            )
            .unwrap();
        let b2 = store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"a1".to_vec()),
            )
            .unwrap();
        let b3 = store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"c1".to_vec()),
            )
            .unwrap();
        let b4 = store
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"c2".to_vec()),
            )
            .unwrap();

        let full_entries = vec![
            file_entry("a/f1.txt", b2),
            file_entry("c/sub1/f1.txt", b3),
            file_entry("c/sub2/f2.txt", b4),
            file_entry("root.txt", b1),
        ];
        let (full_root, full_ct) =
            write_tree_and_cache_tree(&mut store, &full_entries, ObjectFormat::Sha1).unwrap();
        let a_oid = full_ct
            .subtrees
            .iter()
            .find(|s| s.name == "a")
            .and_then(|s| s.oid)
            .unwrap();
        let c_sub2_oid = full_ct
            .subtrees
            .iter()
            .find(|s| s.name == "c")
            .unwrap()
            .subtrees
            .iter()
            .find(|s| s.name == "sub2")
            .and_then(|s| s.oid)
            .unwrap();

        let sparse_entries = vec![
            IndexEntry::sparse_dir("a/".to_owned(), a_oid),
            file_entry("c/sub1/f1.txt", b3),
            IndexEntry::sparse_dir("c/sub2/".to_owned(), c_sub2_oid),
            file_entry("root.txt", b1),
        ];
        let (sparse_root, sparse_ct) =
            write_tree_and_cache_tree(&mut store, &sparse_entries, ObjectFormat::Sha1).unwrap();

        assert_eq!(sparse_root, full_root);
        assert_eq!(sparse_ct.entry_count, sparse_entries.len() as i64);
        assert_eq!(sparse_ct.oid, Some(full_root));
        let a_ct = sparse_ct.subtrees.iter().find(|s| s.name == "a").unwrap();
        assert_eq!(a_ct.entry_count, 1);
        assert_eq!(a_ct.oid, Some(a_oid));
        assert!(a_ct.subtrees.is_empty());
        let c_ct = sparse_ct.subtrees.iter().find(|s| s.name == "c").unwrap();
        assert_eq!(c_ct.entry_count, 2);
        let sub2_ct = c_ct.subtrees.iter().find(|s| s.name == "sub2").unwrap();
        assert_eq!(sub2_ct.entry_count, 1);
        assert_eq!(sub2_ct.oid, Some(c_sub2_oid));
    }

    #[test]
    fn sparse_dir_never_reads_excluded_subtree_from_odb() {
        let dir = tempfile::tempdir().unwrap();
        let objects = dir.path().join("objects");
        std::fs::create_dir_all(&objects).unwrap();
        let mut store = FilesystemGitStore::open(&objects);

        // Synthetic OIDs that do NOT exist in the ODB at all.
        let fake_subtree_oid = Oid::from_bytes(OidKind::Sha1, &[0x42; 20]).unwrap();
        let fake_blob_oid = Oid::from_bytes(OidKind::Sha1, &[0x11; 20]).unwrap();
        let entries = vec![
            IndexEntry::sparse_dir("excluded/".to_owned(), fake_subtree_oid),
            file_entry("root.txt", fake_blob_oid),
        ];
        let (root_oid, ct) =
            write_tree_and_cache_tree(&mut store, &entries, ObjectFormat::Sha1).unwrap();
        assert_eq!(ct.entry_count, 2);
        let raw = store.get(&root_oid).unwrap();
        let decoded = Tree::decode(&raw.payload, OidKind::Sha1).unwrap();
        assert_eq!(decoded.entries.len(), 2);
        assert!(decoded.entries.iter().any(|e| e.name == "excluded"
            && e.mode == TreeMode::Tree
            && e.oid == fake_subtree_oid));
    }

    #[test]
    fn sparse_dir_coexisting_with_child_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let objects = dir.path().join("objects");
        std::fs::create_dir_all(&objects).unwrap();
        let mut store = FilesystemGitStore::open(&objects);
        let oid = Oid::from_bytes(OidKind::Sha1, &[0x33; 20]).unwrap();
        let entries = vec![
            IndexEntry::sparse_dir("a/".to_owned(), oid),
            file_entry("a/child.txt", oid),
        ];
        assert!(write_tree_and_cache_tree(&mut store, &entries, ObjectFormat::Sha1).is_err());
    }
}
