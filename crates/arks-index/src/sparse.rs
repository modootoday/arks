//! Native `SDIR` sparse-index support (`gitformat-index`).
//!
//! Primary: <https://git-scm.com/docs/gitformat-index>
//! Cite: `.spec/sot/arks-index.sot.md` rule 4.

use crate::cache_tree::TREE_SIGNATURE;
use crate::entry::{
    CE_EXTENDED, CE_SKIP_WORKTREE, IndexEntry, MODE_SPARSE_DIR, entries_sorted,
    validate_sparse_dir_entry,
};
use crate::error::IndexError;
use crate::extension::{IndexExtension, SDIR_SIGNATURE};
use crate::index::{Index, sort_entries};
use arks_oid::Oid;
use std::collections::HashSet;

/// Defensive recursion bound to prevent stack overflow on cyclic or malformed tree graphs.
const MAX_TREE_DEPTH: usize = 4096;

impl Index {
    /// Returns `true` if any entry is a sparse-directory entry (`mode == MODE_SPARSE_DIR`
    /// with a trailing `/`).
    pub fn has_sparse_dirs(&self) -> bool {
        self.entries.iter().any(IndexEntry::is_sparse_dir)
    }

    /// Returns `true` if this index is a sparse index (carries the `SDIR` extension
    /// marker or contains at least one sparse-directory entry).
    pub fn is_sparse(&self) -> bool {
        self.extensions
            .iter()
            .any(|e| e.signature == SDIR_SIGNATURE)
            || self.has_sparse_dirs()
    }

    /// Attach or remove the zero-byte `SDIR` extension marker without creating duplicates.
    pub fn set_sparse_marker(&mut self, sparse: bool) {
        self.extensions.retain(|e| e.signature != SDIR_SIGNATURE);
        if sparse {
            self.extensions.push(IndexExtension {
                signature: SDIR_SIGNATURE,
                data: Vec::new(),
            });
        }
    }

    /// Expand all sparse-directory entries recursively using `read_tree`, then clear
    /// the `SDIR` marker and any stale `TREE` cache-tree extension.
    ///
    /// Returns `Ok(false)` without modifying `self` when `!self.is_sparse()`.
    /// Each `read_tree(&oid)` call yields `(mode, name, oid)` tuples for that Git tree.
    /// Subtrees (`mode == MODE_SPARSE_DIR`) recurse into `format!("{prefix}{name}/")`,
    /// while non-tree entries become stage-0 `IndexEntry` values with `CE_EXTENDED` and
    /// `CE_SKIP_WORKTREE` set and zeroed stat fields.
    pub fn expand_sparse<F>(&mut self, mut read_tree: F) -> Result<bool, IndexError>
    where
        F: FnMut(&Oid) -> Result<Vec<(u32, String, Oid)>, IndexError>,
    {
        if !self.is_sparse() {
            return Ok(false);
        }
        let mut expanded = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            if entry.mode == MODE_SPARSE_DIR {
                validate_sparse_dir_entry(entry)?;
                expand_tree_recursive(&entry.path, &entry.oid, &mut read_tree, &mut expanded, 0)?;
            } else {
                expanded.push(entry.clone());
            }
        }
        if !entries_sorted(&expanded) {
            sort_entries(&mut expanded);
        }
        self.entries = expanded;
        self.extensions
            .retain(|e| e.signature != SDIR_SIGNATURE && e.signature != TREE_SIGNATURE);
        Ok(true)
    }

    /// Collapse contiguous runs of stage-0 `CE_SKIP_WORKTREE` entries belonging to
    /// directories outside the active cone (`!dir_in_cone(dir_prefix)`) into single
    /// [`IndexEntry::sparse_dir`] entries, building subtree objects bottom-up via
    /// `build_tree`.
    ///
    /// `dir_in_cone` receives directory prefixes ending with `/` (such as `"docs/"`
    /// or `"packages/lib/"`). Directories containing any unmerged conflict stage
    /// (`stage() != 0`) or any non-`CE_SKIP_WORKTREE` entry remain expanded so only
    /// pure skip-worktree subdirectories collapse.
    ///
    /// Upgrades `self.version` to at least `3`, attaches the zero-byte `SDIR` marker,
    /// removes stale `TREE` extensions, and verifies entries remain strictly sorted.
    pub fn collapse_to_sparse<P, F>(
        &mut self,
        mut dir_in_cone: P,
        mut build_tree: F,
    ) -> Result<bool, IndexError>
    where
        P: FnMut(&str) -> bool,
        F: FnMut(&[(u32, &str, Oid)]) -> Result<Oid, IndexError>,
    {
        if !entries_sorted(&self.entries) {
            return Err(IndexError::UnsortedEntries);
        }
        for entry in &self.entries {
            if entry.mode == MODE_SPARSE_DIR {
                validate_sparse_dir_entry(entry)?;
            }
        }
        let mut out = Vec::with_capacity(self.entries.len());
        let mut collapsed_any = false;
        collapse_level(
            &self.entries,
            "",
            &mut dir_in_cone,
            &mut build_tree,
            &mut out,
            &mut collapsed_any,
            0,
        )?;
        if !entries_sorted(&out) {
            return Err(IndexError::UnsortedEntries);
        }
        self.entries = out;
        self.version = self.version.max(3);
        self.extensions.retain(|e| e.signature != TREE_SIGNATURE);
        self.set_sparse_marker(true);
        Ok(collapsed_any || self.is_sparse())
    }
}

fn expand_tree_recursive<F>(
    prefix: &str,
    tree_oid: &Oid,
    read_tree: &mut F,
    out: &mut Vec<IndexEntry>,
    depth: usize,
) -> Result<(), IndexError>
where
    F: FnMut(&Oid) -> Result<Vec<(u32, String, Oid)>, IndexError>,
{
    if depth >= MAX_TREE_DEPTH {
        return Err(IndexError::Corrupt(
            "sparse-directory tree expansion exceeded maximum depth".into(),
        ));
    }
    let items = read_tree(tree_oid)?;
    for (mode, name, oid) in items {
        if name.as_bytes().contains(&0) {
            return Err(IndexError::PathNul);
        }
        if name.is_empty() || name.contains('/') {
            return Err(IndexError::Corrupt(format!(
                "invalid tree entry name {name:?} under {prefix:?}"
            )));
        }
        if mode == MODE_SPARSE_DIR {
            let child_prefix = format!("{prefix}{name}/");
            expand_tree_recursive(&child_prefix, &oid, read_tree, out, depth + 1)?;
        } else {
            let path = format!("{prefix}{name}");
            out.push(IndexEntry {
                ctime_sec: 0,
                ctime_nsec: 0,
                mtime_sec: 0,
                mtime_nsec: 0,
                dev: 0,
                ino: 0,
                mode,
                uid: 0,
                gid: 0,
                size: 0,
                oid,
                flags: CE_EXTENDED,
                flags_extended: Some(CE_SKIP_WORKTREE),
                path,
            });
        }
    }
    Ok(())
}

fn collapse_level<P, F>(
    entries: &[IndexEntry],
    prefix: &str,
    dir_in_cone: &mut P,
    build_tree: &mut F,
    out: &mut Vec<IndexEntry>,
    collapsed_any: &mut bool,
    depth: usize,
) -> Result<(), IndexError>
where
    P: FnMut(&str) -> bool,
    F: FnMut(&[(u32, &str, Oid)]) -> Result<Oid, IndexError>,
{
    if depth >= MAX_TREE_DEPTH {
        return Err(IndexError::Corrupt(
            "sparse-directory collapse exceeded maximum depth".into(),
        ));
    }
    let mut i = 0usize;
    while i < entries.len() {
        let entry = &entries[i];
        let rel = entry.path.strip_prefix(prefix).ok_or_else(|| {
            IndexError::Corrupt(format!(
                "index entry {:?} missing expected prefix {:?}",
                entry.path, prefix
            ))
        })?;
        let Some((dir_name, _rest)) = rel.split_once('/') else {
            out.push(entry.clone());
            i += 1;
            continue;
        };
        if dir_name.is_empty() {
            return Err(IndexError::Corrupt(format!(
                "empty directory component in index path {:?}",
                entry.path
            )));
        }
        let child_prefix = format!("{prefix}{dir_name}/");
        let mut end = i + 1;
        while end < entries.len() && entries[end].path.starts_with(&child_prefix) {
            end += 1;
        }
        let slice = &entries[i..end];

        if slice.len() == 1 && slice[0].is_sparse_dir() && slice[0].path == child_prefix {
            out.push(slice[0].clone());
            i = end;
            continue;
        }
        if slice.iter().any(|e| e.path == child_prefix) {
            return Err(IndexError::Corrupt(format!(
                "sparse-directory entry {:?} coexists with child entries",
                child_prefix
            )));
        }

        let all_collapsible = slice.iter().all(|e| e.stage() == 0 && e.is_skip_worktree());

        if all_collapsible && !dir_in_cone(&child_prefix) {
            let tree_oid = build_dir_tree(slice, &child_prefix, build_tree, depth + 1)?;
            out.push(IndexEntry::sparse_dir(child_prefix, tree_oid));
            *collapsed_any = true;
        } else {
            collapse_level(
                slice,
                &child_prefix,
                dir_in_cone,
                build_tree,
                out,
                collapsed_any,
                depth + 1,
            )?;
        }
        i = end;
    }
    Ok(())
}

fn build_dir_tree<'a, F>(
    slice: &'a [IndexEntry],
    prefix: &str,
    build_tree: &mut F,
    depth: usize,
) -> Result<Oid, IndexError>
where
    F: FnMut(&[(u32, &str, Oid)]) -> Result<Oid, IndexError>,
{
    if depth >= MAX_TREE_DEPTH {
        return Err(IndexError::Corrupt(
            "sparse-directory tree build exceeded maximum depth".into(),
        ));
    }
    let mut tree_entries: Vec<(u32, &'a str, Oid)> = Vec::new();
    let mut seen: HashSet<&'a str> = HashSet::with_capacity(slice.len().min(64));
    let mut i = 0usize;
    while i < slice.len() {
        let entry = &slice[i];
        let rel = entry.path.strip_prefix(prefix).ok_or_else(|| {
            IndexError::Corrupt(format!(
                "index entry {:?} missing expected prefix {:?}",
                entry.path, prefix
            ))
        })?;
        if let Some((dir_name, _rest)) = rel.split_once('/') {
            if dir_name.is_empty() {
                return Err(IndexError::Corrupt(format!(
                    "empty directory component in index path {:?}",
                    entry.path
                )));
            }
            if !seen.insert(dir_name) {
                return Err(IndexError::Corrupt(format!(
                    "duplicate tree entry {:?} under {:?}",
                    dir_name, prefix
                )));
            }
            let child_prefix = format!("{prefix}{dir_name}/");
            let mut end = i + 1;
            while end < slice.len() && slice[end].path.starts_with(&child_prefix) {
                end += 1;
            }
            let sub_slice = &slice[i..end];
            let sub_oid = if sub_slice.len() == 1
                && sub_slice[0].is_sparse_dir()
                && sub_slice[0].path == child_prefix
            {
                sub_slice[0].oid
            } else {
                if sub_slice.iter().any(|e| e.path == child_prefix) {
                    return Err(IndexError::Corrupt(format!(
                        "sparse-directory entry {:?} coexists with child entries",
                        child_prefix
                    )));
                }
                build_dir_tree(sub_slice, &child_prefix, build_tree, depth + 1)?
            };
            tree_entries.push((MODE_SPARSE_DIR, dir_name, sub_oid));
            i = end;
        } else {
            if rel.is_empty() {
                return Err(IndexError::Corrupt(format!(
                    "empty entry name under prefix {:?}",
                    prefix
                )));
            }
            if !seen.insert(rel) {
                return Err(IndexError::Corrupt(format!(
                    "duplicate tree entry {:?} under {:?}",
                    rel, prefix
                )));
            }
            tree_entries.push((entry.mode, rel, entry.oid));
            i += 1;
        }
    }
    tree_entries.sort_by(cmp_git_tree_entries);
    build_tree(&tree_entries)
}

/// Canonical Git tree sort order (`gitformat-tree`): compare names as unsigned bytes,
/// treating tree entries (`MODE_SPARSE_DIR`) as if followed by `/`.
fn cmp_git_tree_entries(a: &(u32, &str, Oid), b: &(u32, &str, Oid)) -> std::cmp::Ordering {
    let ab = a.1.as_bytes();
    let bb = b.1.as_bytes();
    let min_len = ab.len().min(bb.len());
    match ab[..min_len].cmp(&bb[..min_len]) {
        std::cmp::Ordering::Equal => {
            let next_a = if ab.len() > min_len {
                Some(ab[min_len])
            } else if a.0 == MODE_SPARSE_DIR {
                Some(b'/')
            } else {
                None
            };
            let next_b = if bb.len() > min_len {
                Some(bb[min_len])
            } else if b.0 == MODE_SPARSE_DIR {
                Some(b'/')
            } else {
                None
            };
            next_a.cmp(&next_b)
        }
        other => other,
    }
}
