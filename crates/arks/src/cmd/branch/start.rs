//! The commit that `checkout` and `switch` start from, and what they say when it is none.
//!
//! Primary: <https://git-scm.com/docs/git-checkout>, <https://git-scm.com/docs/git-switch>. The
//! words are measured with git 2.56.1.

use crate::cmd::reset_head::on_unborn_branch;
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;

/// The commit of `HEAD`. There is none before the first commit, and when the file of the branch
/// is damaged or names an object that is not there.
pub(super) fn born_head(repo: &Repository) -> CliResult<Oid> {
    let head = repo.head_oid().ok();
    head.filter(|head| repo.get_object(head).is_ok())
        .ok_or_else(|| CliError::fatal("You are on a branch yet to be born"))
}

/// `HEAD`, or `None` before the first commit.
pub(super) fn head_or_unborn(repo: &Repository) -> CliResult<Option<Oid>> {
    let is_unborn = repo.refs().check_tables("HEAD").is_ok() && on_unborn_branch(repo)?;
    match is_unborn {
        true => Ok(None),
        false => born_head(repo).map(Some),
    }
}
