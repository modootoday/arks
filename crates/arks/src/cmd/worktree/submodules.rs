//! Work trees with submodules in them.

use super::WorktreeInfo;
use crate::error::{CliError, CliResult};
use crate::util::read_index;
use arks_repo::Repository;

/// A work tree with a submodule that was initialised in it cannot be moved, and removed only by
/// force (SUB-008). Its record says so, also when its `.git` file is gone.
/// Cite: <https://git-scm.com/docs/git-worktree> (`move`, `remove`).
pub(super) fn refuse(target: &WorktreeInfo) -> CliResult<()> {
    let Some(admin) = &target.admin else {
        return Ok(());
    };
    let mut has_submodule = admin.join("modules").is_dir();
    if !has_submodule && let Ok(repo) = Repository::open(admin) {
        let index = read_index(&repo).map_err(|why| CliError::fatal(why.to_string()))?;
        let mut submodules = index.entries.iter().filter(|e| e.mode == 0o160000);
        has_submodule = submodules.any(|e| target.path.join(&e.path).join(".git").exists());
    }
    match has_submodule {
        true => Err(CliError::fatal(
            "working trees containing submodules cannot be moved or removed",
        )),
        false => Ok(()),
    }
}
