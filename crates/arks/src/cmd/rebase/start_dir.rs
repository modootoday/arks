//! The directory a rebase is started in.
//!
//! Cite: git-rebase(1), <https://git-scm.com/docs/git-rebase>.

use crate::error::CliResult;
use crate::util::{open_repo, work_tree};

/// Work from the top of the work tree, as git does: the new base may not have
/// the directory the command was started in. Relative names of the repository still count from
/// there.
pub(super) fn go_to_the_top() -> CliResult<()> {
    let Ok(work) = open_repo().and_then(|repo| work_tree(&repo)) else {
        return Ok(());
    };
    let (Ok(top), Ok(here)) = (work.canonicalize(), std::env::current_dir()) else {
        return Ok(());
    };
    let here = here.canonicalize()?;
    if here != top && here.starts_with(&top) {
        // Not `top`: on Windows that has the `\\?\` form, which shells do not accept.
        std::env::set_current_dir(&work)?;
    }
    Ok(())
}
