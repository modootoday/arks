//! The commit that `checkout` and `switch` start from, and what they say when it is none.
//!
//! Primary: <https://git-scm.com/docs/git-checkout>, <https://git-scm.com/docs/git-switch>. The
//! words are measured with git 2.56.1.

use crate::cmd::reset_head::on_unborn_branch;
use crate::cmd::shared::{ObjKind, peel_to_kind};
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;

/// The commit of `HEAD`. There is none before the first commit, and when the file of the branch
/// is damaged or names an object that is not there.
pub(super) fn born_head(repo: &Repository) -> CliResult<Oid> {
    last_commit(repo).ok_or_else(|| CliError::fatal("You are on a branch yet to be born"))
}

/// The same, for a switch to a commit that is named: it leaves also a damaged branch.
pub(super) fn last_commit(repo: &Repository) -> Option<Oid> {
    let head = repo.head_oid().ok();
    head.filter(|head| repo.get_object(head).is_ok())
}

/// `HEAD`, or `None` before the first commit.
pub(super) fn head_or_unborn(repo: &Repository) -> CliResult<Option<Oid>> {
    let is_unborn = repo.refs().check_tables("HEAD").is_ok() && on_unborn_branch(repo)?;
    match is_unborn {
        true => Ok(None),
        false => born_head(repo).map(Some),
    }
}

/// `found`, for which the user wrote `rev`, or the commit that a tag there leads to.
pub(super) fn commit_of(repo: &Repository, found: CliResult<Oid>, rev: &str) -> CliResult<Oid> {
    let oid = match found {
        Err(error) if !is_plain(rev, &error) => return Err(no_reference(rev)),
        found => found?,
    };
    peel_to_kind(repo, &oid, ObjKind::Commit, rev).map_err(|_| {
        match peel_to_kind(repo, &oid, ObjKind::Tree, rev) {
            Ok(_) => is_a_tree(rev),
            Err(_) => is_a_file(&oid),
        }
    })
}

/// Whether the error says already what is wrong: there is no upstream, or the log is too short.
pub(super) fn is_plain(rev: &str, error: &CliError) -> bool {
    rev.contains("@{") && matches!(error, CliError::Exit(128, _))
}

pub(super) fn no_reference(rev: &str) -> CliError {
    CliError::fatal(format!("invalid reference: {rev}"))
}

pub(super) fn is_a_tree(rev: &str) -> CliError {
    CliError::fatal(format!("Cannot switch branch to a non-commit '{rev}'"))
}

pub(super) fn is_a_file(oid: &Oid) -> CliError {
    CliError::fatal(format!("unable to read tree ({oid})"))
}
