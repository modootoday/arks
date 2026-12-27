//! The commits that the command line of `rebase` names.
//!
//! Cite: git-rebase(1), `--onto`, <https://git-scm.com/docs/git-rebase>.

use crate::cmd::shared::{ObjKind, peel_to_kind, resolve_rev};
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;

pub(super) fn resolve_commit(repo: &Repository, rev: &str) -> CliResult<Oid> {
    let oid = resolve_rev(repo, rev)?;
    peel_to_kind(repo, &oid, ObjKind::Commit, rev)
}

/// The commit that `--onto` names; `A...B` is their merge base.
pub(super) fn named_onto(repo: &Repository, name: &str) -> CliResult<Oid> {
    let Some((a, b)) = name.split_once("...") else {
        return resolve_commit(repo, name)
            .map_err(|_| CliError::fatal(format!("Does not point to a valid commit '{name}'")));
    };
    let none = || CliError::fatal(format!("'{name}': need exactly one merge base"));
    let side = |rev: &str| {
        resolve_commit(repo, if rev.is_empty() { "HEAD" } else { rev }).map_err(|_| none())
    };
    match arks_repo::merge_bases(repo, &side(a)?, &side(b)?)?[..] {
        [base] => Ok(base),
        _ => Err(none()),
    }
}
