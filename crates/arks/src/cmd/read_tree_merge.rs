//! The merges of `read-tree`: one, two or three trees with the index.
//!
//! Primary: <https://git-scm.com/docs/git-read-tree> ("Single Tree Merge", "Two Tree Merge",
//! "3-Way Merge", `--reset`, `--aggressive`).

use super::index_plumbing::{Blob, zero_entry};
use crate::error::{CliError, CliResult};
use arks_index::IndexEntry;
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Files = BTreeMap<String, Blob>;

/// What a merge is made from, and the new index and the changes of the work tree it comes to.
pub(super) struct Merge<'a> {
    /// The entries of the index without a conflict.
    pub(super) cur: &'a BTreeMap<String, IndexEntry>,
    pub(super) aggressive: bool,
    /// `--reset`
    pub(super) reset: bool,
    /// Refuse to change the path when its file was edited, or is not tracked and in the way.
    pub(super) check_clean: &'a dyn Fn(&str) -> CliResult<()>,
    /// With `--reset -u`: does the file have to be written again?
    pub(super) is_edited: &'a dyn Fn(&IndexEntry) -> bool,
    pub(super) result: Vec<IndexEntry>,
    /// The paths whose file is written, or removed, with `-u`.
    pub(super) writes: Vec<(String, Option<Blob>)>,
}

fn same(e: &IndexEntry, b: &Blob) -> bool {
    e.oid == b.oid && e.mode == b.mode
}

impl Merge<'_> {
    pub(super) fn merge(&mut self, trees: &[Files]) -> CliResult<()> {
        match trees {
            [] => Ok(()),
            [tree] => self.one_tree(tree),
            _ if self.reset => self.one_tree(&trees[trees.len() - 1]),
            [head, new] => self.two_trees(head, new),
            [.., base, ours, theirs] => self.three_trees(base, ours, theirs),
        }
    }

    /// `--reset` discards unmerged entries and local changes.
    fn one_tree(&mut self, t: &Files) -> CliResult<()> {
        for (p, b) in t {
            match self.cur.get(p) {
                Some(e) if same(e, b) => {
                    let mut keep = e.clone();
                    if self.reset && (self.is_edited)(e) {
                        self.writes.push((p.clone(), Some(*b)));
                        keep = zero_entry(p, b.oid, b.mode, 0);
                    }
                    self.result.push(keep);
                }
                _ => {
                    if !self.reset {
                        (self.check_clean)(p)?;
                    }
                    self.result.push(zero_entry(p, b.oid, b.mode, 0));
                    self.writes.push((p.clone(), Some(*b)));
                }
            }
        }
        for p in self.cur.keys() {
            if !t.contains_key(p) {
                if !self.reset {
                    (self.check_clean)(p)?;
                }
                self.writes.push((p.clone(), None));
            }
        }
        Ok(())
    }

    fn two_trees(&mut self, h: &Files, m: &Files) -> CliResult<()> {
        let paths: BTreeSet<&String> = h.keys().chain(m.keys()).chain(self.cur.keys()).collect();
        for p in paths {
            let (hv, mv, iv) = (h.get(p), m.get(p), self.cur.get(p));
            let i_is = |b: Option<&Blob>| match (iv, b) {
                (None, None) => true,
                (Some(e), Some(b)) => same(e, b),
                _ => false,
            };
            if hv == mv {
                if let Some(e) = iv {
                    self.result.push(e.clone());
                }
                continue;
            }
            if i_is(mv) {
                if let Some(e) = iv {
                    self.result.push(e.clone());
                }
                continue;
            }
            if !i_is(hv) {
                return Err(CliError::Exit(
                    128,
                    format!("error: Entry '{p}' would be overwritten by merge. Cannot merge."),
                ));
            }
            (self.check_clean)(p)?;
            match mv {
                Some(b) => {
                    self.result.push(zero_entry(p, b.oid, b.mode, 0));
                    self.writes.push((p.clone(), Some(*b)));
                }
                None => self.writes.push((p.clone(), None)),
            }
        }
        Ok(())
    }

    fn three_trees(&mut self, o: &Files, a: &Files, b: &Files) -> CliResult<()> {
        let paths: BTreeSet<&String> = o
            .keys()
            .chain(a.keys())
            .chain(b.keys())
            .chain(self.cur.keys())
            .collect();
        for p in paths {
            let (ov, av, bv) = (o.get(p), a.get(p), b.get(p));
            let iv = self.cur.get(p);
            // The index must match HEAD (stage 2) for every path it holds.
            let index_ok = match (iv, av) {
                (None, _) => true,
                (Some(e), Some(x)) => same(e, x),
                (Some(_), None) => false,
            };
            let merged: Option<Option<Blob>> = match (ov, av, bv) {
                (_, Some(x), Some(y)) if x == y => Some(Some(*x)),
                (Some(oo), Some(x), Some(y)) if oo == x => Some(Some(*y)),
                (Some(oo), Some(x), Some(y)) if oo == y => Some(Some(*x)),
                (None, Some(x), None) => Some(Some(*x)),
                (None, None, Some(y)) => Some(Some(*y)),
                (None, None, None) => Some(None),
                (Some(_), None, None) if self.aggressive => Some(None),
                (Some(oo), None, Some(y)) if self.aggressive && oo == y => Some(None),
                (Some(oo), Some(x), None) if self.aggressive && oo == x => Some(None),
                _ => None,
            };
            if !index_ok {
                // A path the merge leaves exactly as the index has it is fine.
                let keeps = matches!((merged, iv), (Some(Some(m)), Some(e)) if same(e, &m));
                if !keeps {
                    return Err(CliError::Exit(
                        128,
                        format!("error: Entry '{p}' would be overwritten by merge. Cannot merge."),
                    ));
                }
            }
            let changes_index = match (merged, iv) {
                (Some(Some(m)), Some(e)) => !same(e, &m),
                (Some(None), Some(_)) => true,
                (None, Some(_)) => true,
                (Some(Some(_)), None) => true,
                _ => false,
            };
            if changes_index {
                (self.check_clean)(p)?;
            }
            match merged {
                Some(Some(m)) => match iv {
                    Some(e) if same(e, &m) => self.result.push(e.clone()),
                    _ => {
                        self.result.push(zero_entry(p, m.oid, m.mode, 0));
                        if av != Some(&m) {
                            self.writes.push((p.clone(), Some(m)));
                        }
                    }
                },
                Some(None) => {
                    if av.is_some() || iv.is_some() {
                        self.writes.push((p.clone(), None));
                    }
                }
                None => {
                    for (stage, v) in [(1u16, ov), (2, av), (3, bv)] {
                        if let Some(x) = v {
                            self.result.push(zero_entry(p, x.oid, x.mode, stage));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
