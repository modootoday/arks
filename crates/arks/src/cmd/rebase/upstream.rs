//! The commits of a rebase, or of a series of mails, that upstream has already.
//!
//! Primary: <https://git-scm.com/docs/git-rebase> (`--reapply-cherry-picks`).

use crate::cmd::log_format::read_commit;
use crate::cmd::patch_id::{is_of_nothing, of_both_sides};
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;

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
