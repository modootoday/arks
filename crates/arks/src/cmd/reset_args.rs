//! What the arguments of `reset` name: a revision, and paths.
//!
//! Primary: <https://git-scm.com/docs/git-reset> and <https://git-scm.com/docs/gitcli>. The
//! messages are those of stock git 2.43.0 and 2.56.1.

use super::pathspec_args;
use super::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::work_tree;
use arks_repo::Repository;

pub(super) struct Named {
    pub revision: String,
    pub paths: Vec<String>,
}

/// `args` stand before a `--` when there is one (`dashdash`), and `after` behind it. One argument
/// alone in front of a `--` is a revision, on a branch without a commit (`unborn`) also `HEAD`.
/// In every other case the first argument has to name either a revision or a path. A command that
/// was started outside of the work tree takes the revision when it names both. With `patch` a
/// revision stands for its files.
pub(super) fn read(
    repo: &Repository,
    args: &[String],
    dashdash: bool,
    after: Vec<String>,
    unborn: bool,
    patch: bool,
) -> CliResult<Named> {
    let mut paths: Vec<String> = args.iter().skip(1).cloned().collect();
    paths.extend(after);
    let mut revision = "HEAD".to_string();
    let Some(first) = args.first() else {
        return Ok(Named { revision, paths });
    };
    let only_revision = dashdash && args.len() == 1;
    if unborn && only_revision && matches!(first.as_str(), "HEAD" | "@") {
        return Ok(Named { revision, paths });
    }
    let is_revision = resolve_rev(repo, first).is_ok();
    if only_revision && !is_revision {
        let what = if paths.is_empty() && !patch {
            "revision"
        } else {
            "tree"
        };
        return Err(CliError::fatal(format!(
            "Failed to resolve '{first}' as a valid {what}."
        )));
    }
    match (
        is_revision,
        !only_revision && pathspec_args::may_be_path(first)?,
    ) {
        (true, true) if !starts_outside(repo)? => {
            return Err(ambiguous(first, "both revision and filename"));
        }
        (true, _) => revision.clone_from(first),
        (false, true) => paths.insert(0, first.clone()),
        (false, false) => {
            let what = "unknown revision or path not in the working tree.";
            return Err(ambiguous(first, what));
        }
    }
    Ok(Named { revision, paths })
}

/// A repository without a work tree has only an outside.
fn starts_outside(repo: &Repository) -> CliResult<bool> {
    work_tree(repo).map_or(Ok(true), |work| pathspec_args::is_outside(&work))
}

fn ambiguous(arg: &str, what: &str) -> CliError {
    CliError::fatal(format!(
        "ambiguous argument '{arg}': {what}\n\
         Use '--' to separate paths from revisions, like this:\n\
         'git <command> [<revision>...] -- [<file>...]'"
    ))
}
