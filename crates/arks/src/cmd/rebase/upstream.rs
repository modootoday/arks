//! The commits of a rebase that upstream has already.
//!
//! Primary: <https://git-scm.com/docs/git-rebase> (`--reapply-cherry-picks`).

use crate::cmd::log_format::read_commit;
use crate::cmd::patch_id::{is_of_nothing, of_commit};
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;

/// Divide `order` into the commits whose change is in `upstream` but not in `head`, and the ones
/// to pick. A commit that changes nothing is there already only for `--apply`.
pub(super) fn part(
    repo: &Repository,
    order: Vec<Oid>,
    upstream: Oid,
    head: Oid,
    apply: bool,
) -> CliResult<(Vec<Oid>, Vec<Oid>)> {
    let ours = arks_repo::ancestor_set(repo, head)?;
    let mut theirs = HashSet::new();
    let mut queue = vec![upstream];
    let mut seen = HashSet::new();
    while let Some(c) = queue.pop() {
        if ours.contains(&c) || !seen.insert(c) {
            continue;
        }
        let commit = read_commit(repo, &c)?;
        theirs.extend(of_commit(repo, &commit)?);
        queue.extend(commit.parents);
    }
    theirs.retain(|id| apply || !is_of_nothing(id));
    if theirs.is_empty() {
        return Ok((Vec::new(), order));
    }
    let (mut there, mut picks) = (Vec::new(), Vec::new());
    for c in order {
        let id = of_commit(repo, &read_commit(repo, &c)?)?;
        if id.is_some_and(|id| theirs.contains(&id)) {
            there.push(c);
        } else {
            picks.push(c);
        }
    }
    Ok((there, picks))
}
