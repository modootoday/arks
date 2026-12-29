//! The commits of a rebase: their order, the empty ones, and those that upstream has already, as
//! for a series of mails.
//!
//! Primary: <https://git-scm.com/docs/git-rebase> (`--reapply-cherry-picks`).

use crate::cmd::log_format::{ChildFirst, child_first_order, read_commit};
use crate::cmd::patch_id::{is_of_nothing, of_both_sides};
use crate::error::CliResult;
use arks_object::Commit;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};

/// The commits of `range` that a rebase replays: no merges, parents first, and
/// each line of history in one piece. This is the reverse of
/// `git rev-list --topo-order`, which counts the merges too.
pub(super) fn oldest_first(repo: &Repository, range: &[Oid]) -> CliResult<Vec<Oid>> {
    let mut parents = HashMap::new();
    for c in range {
        parents.insert(*c, read_commit(repo, c)?.parents);
    }
    let mut order = child_first_order(range, |c| parents[c].clone(), |_| 0, ChildFirst::Topo);
    order.retain(|c| parents[c].len() < 2);
    order.reverse();
    Ok(order)
}

/// Whether a commit has the files of its parent, or none when it is the first one.
pub(super) fn changes_nothing(repo: &Repository, c: &Commit) -> CliResult<bool> {
    Ok(match c.parents.first() {
        Some(parent) => read_commit(repo, parent)?.tree == c.tree,
        None => repo.get_object(&c.tree)?.payload.is_empty(),
    })
}

/// Those of `commits` that were empty from the start.
pub(super) fn empty_among(repo: &Repository, commits: &[Oid]) -> CliResult<HashSet<Oid>> {
    let mut empty = HashSet::new();
    for oid in commits {
        if changes_nothing(repo, &read_commit(repo, oid)?)? {
            empty.insert(*oid);
        }
    }
    Ok(empty)
}

/// Divide `order` into the commits whose change is in `upstream` but not in `head`, and the ones
/// to pick. A commit that changes nothing is there already only with
/// `compare_empty`, when upstream has such a commit too.
pub(in crate::cmd) fn part(
    repo: &Repository,
    order: Vec<Oid>,
    upstream: Oid,
    head: Oid,
    compare_empty: bool,
) -> CliResult<(Vec<Oid>, Vec<Oid>)> {
    let ours = arks_repo::ancestor_set(repo, head)?;
    let mut theirs = Vec::new();
    let mut queue = vec![upstream];
    let mut seen = HashSet::new();
    while let Some(c) = queue.pop() {
        if ours.contains(&c) || !seen.insert(c) {
            continue;
        }
        theirs.push(c);
        queue.extend(read_commit(repo, &c)?.parents);
    }
    let mut ids = of_both_sides(repo, &theirs, &order)?;
    ids.retain(|_, id| compare_empty || !is_of_nothing(id));
    let upstream_has: HashSet<&String> = theirs.iter().filter_map(|c| ids.get(c)).collect();
    let is_there = |c: &Oid| ids.get(c).is_some_and(|id| upstream_has.contains(id));
    let (there, picks) = order.into_iter().partition(is_there);
    Ok((there, picks))
}
