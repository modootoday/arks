//! Where a rebase puts the commits: `--onto`, `--keep-base`, else the upstream.
//!
//! Cite: <https://git-scm.com/docs/git-rebase> (`--onto`, `--keep-base`).

use crate::cmd::shared::{ObjKind, peel_to_kind, resolve_rev};
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;

pub(super) fn resolve_commit(repo: &Repository, rev: &str) -> CliResult<Oid> {
    let oid = resolve_rev(repo, rev)?;
    peel_to_kind(repo, &oid, ObjKind::Commit, rev)
}

/// The commit of `--onto <name>`; `a...b` is the merge base of the two.
pub(super) fn named(repo: &Repository, name: &str) -> CliResult<Oid> {
    let Some((a, b)) = name.split_once("...") else {
        return resolve_commit(repo, name)
            .map_err(|_| CliError::fatal(format!("Does not point to a valid commit '{name}'")));
    };
    let none = || CliError::fatal(format!("'{name}': need exactly one merge base"));
    let side = |rev: &str| {
        resolve_commit(repo, if rev.is_empty() { "HEAD" } else { rev }).map_err(|_| none())
    };
    only_merge_base(repo, &side(a)?, &side(b)?)?.ok_or_else(none)
}

/// `--keep-base`: the merge base of `branch` and the upstream, which the user calls `name`.
pub(super) fn kept(
    repo: &Repository,
    upstream: Option<Oid>,
    name: &str,
    branch: &str,
) -> CliResult<Oid> {
    let tip = resolve_commit(repo, branch)?;
    let base = match upstream {
        Some(upstream) => only_merge_base(repo, &upstream, &tip)?,
        None => None,
    };
    base.ok_or_else(|| {
        CliError::fatal(format!("'{name}': need exactly one merge base with branch"))
    })
}

/// The merge base of two commits, when there is exactly one.
fn only_merge_base(repo: &Repository, a: &Oid, b: &Oid) -> CliResult<Option<Oid>> {
    let bases = arks_repo::merge_bases(repo, a, b)?;
    Ok(match bases[..] {
        [base] => Some(base),
        _ => None,
    })
}
