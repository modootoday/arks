//! The commit or tree that `restore` takes files from.
//!
//! It is looked up before anything else: a commit that cannot be read is not a commit without
//! files, and `restore` would remove every file it is asked for.
//! Primary: <https://git-scm.com/docs/git-restore>.

use crate::cmd::rev_spellings::branch_or_rev;
use crate::cmd::shared::{ObjKind, peel_to_kind};
use crate::cmd::switch_tree::empty_tree;
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;

/// The tree of `source`, or of `HEAD`.
pub(crate) fn tree_of(repo: &Repository, source: Option<&str>) -> CliResult<Oid> {
    let name = source.unwrap_or("HEAD");
    let found = match source {
        Some(rev) => branch_or_rev(repo, rev),
        None => repo.head_oid().map_err(CliError::from),
    };
    let found = match found {
        Ok(oid) => oid,
        // This says already that there is no upstream, or that the log is too short.
        Err(e @ CliError::Exit(128, _)) if name.contains("@{") => return Err(e),
        Err(_) => return Err(CliError::fatal(format!("could not resolve '{name}'"))),
    };
    // git knows this tree also where the repository does not have it.
    if found == empty_tree(repo)? {
        return Ok(found);
    }
    peel_to_kind(repo, &found, ObjKind::Tree, name)
        .map_err(|_| CliError::fatal(format!("unable to read tree ({found})")))
}
