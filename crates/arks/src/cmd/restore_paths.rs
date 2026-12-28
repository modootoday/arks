//! Which paths `checkout [<tree-ish>] -- <pathspec>...` and `restore` take.
//!
//! Primary: <https://git-scm.com/docs/git-checkout> and <https://git-scm.com/docs/git-restore>
//! (`<pathspec>`).

use arks_index::{CE_INTENT_TO_ADD, Index};
use arks_oid::Oid;
use std::collections::{HashMap, HashSet};

/// The files marked with `--skip-worktree` that no path argument selects: all of them when the
/// source is the index, else those that `tree` has not, or has as the index has them.
/// `--ignore-skip-worktree-bits` is the option to select them too.
pub(super) fn left_alone(
    index: &Index,
    tree: Option<&HashMap<String, (Oid, u32)>>,
) -> HashSet<String> {
    let marked = index.entries.iter().filter(|e| e.is_skip_worktree());
    marked
        .filter(|e| {
            let there = tree.and_then(|tree| tree.get(&e.path));
            there.is_none_or(|there| *there == (e.oid, e.mode))
        })
        .map(|e| e.path.clone())
        .collect()
}

/// Whether the index has this version of the path already. Such an entry stays, with its marks.
pub(super) fn has_entry(index: &Index, path: &str, oid: &Oid, mode: u32) -> bool {
    let announced = |flags: Option<u16>| flags.is_some_and(|f| f & CE_INTENT_TO_ADD != 0);
    index.entries.iter().any(|e| {
        e.path == path
            && e.stage() == 0
            && (e.oid, e.mode) == (*oid, mode)
            && !announced(e.flags_extended)
    })
}
