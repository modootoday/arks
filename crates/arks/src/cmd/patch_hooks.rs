//! The hooks around a patch: `am`, and `rebase --apply`, which applies its commits
//! the same way.
//!
//! Cite: <https://git-scm.com/docs/githooks#_applypatch_msg>.

use crate::cmd::dry_run_index::{index_is_locked, refuse_locked};
use crate::cmd::hooks::{format_hook_arg_path, run_sync_hook_with_args};
use crate::error::{CliError, CliResult};
use arks_index::{IndexError, SavedIndex};
use arks_repo::Repository;
use std::fs;
use std::path::Path;

const MESSAGE: &str = "final-commit";

/// `applypatch-msg <file>`, before the patch is applied. The file in `dir` holds the
/// message, also for the commit that `--continue` makes.
pub(crate) fn before_patch(
    repo: &Repository,
    dir: &Path,
    no_verify: bool,
    message: &str,
) -> CliResult<()> {
    let file = dir.join(MESSAGE);
    fs::write(&file, message)?;
    let work = crate::util::work_tree(repo).ok();
    let file = format_hook_arg_path(work.as_deref(), &file);
    ask(repo, no_verify, "applypatch-msg", &[file.as_str()])
}

/// The message that [`before_patch`] has left.
pub(crate) fn message(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join(MESSAGE)).ok()
}

/// The next patch has a message of its own.
pub(crate) fn forget(dir: &Path) {
    let _ = fs::remove_file(dir.join(MESSAGE));
}

/// `pre-applypatch`: the patch is applied, the commit is not made yet. As in git,
/// the commit does not have what the hook stages, and the index loses it again.
/// When somebody holds `index.lock` then, there is no commit.
pub(crate) fn before_commit(repo: &Repository, no_verify: bool) -> CliResult<()> {
    let index = SavedIndex::take(&repo.index_path());
    ask(repo, no_verify, "pre-applypatch", &[])?;
    refuse_locked(repo)?;
    match index.map(|index| index.put_back()) {
        Some(Err(IndexError::LockFailed(_))) => Err(index_is_locked(repo)),
        Some(put_back) => Ok(put_back?),
        None => Ok(()),
    }
}

/// `post-applypatch` cannot change the outcome.
pub(crate) fn after_commit(repo: &Repository) {
    let _ = run_sync_hook_with_args(repo, false, "post-applypatch", &[], None);
}

/// A hook that refuses has said why; nothing is added.
fn ask(repo: &Repository, no_verify: bool, name: &str, args: &[&str]) -> CliResult<()> {
    run_sync_hook_with_args(repo, no_verify, name, args, None).map_err(|_| CliError::silent(1))
}
