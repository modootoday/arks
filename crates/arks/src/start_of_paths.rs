//! Where the relative path of a remote starts, in the configuration as on the command line.
//!
//! A command that is started inside the work tree takes `../x.git` from the top of the work
//! tree; one that is started elsewhere, as in a bare repository, in the git directory or with
//! `--git-dir` alone, takes it from the current directory. `clone` always does the latter.
//! Measured with git 2.43.0 and 2.56.1; the pages do not name it.

use std::path::PathBuf;

/// The top of the work tree when the current directory is below it.
pub(crate) fn of_a_remote() -> Option<PathBuf> {
    // The command works in a submodule: the repository that was named is another one.
    if arks_config::is_in_another_repository() {
        return None;
    }
    let repo = crate::util::open_repo_unchecked().ok()??;
    let top = repo.work_tree()?;
    let real_top = top.canonicalize().ok()?;
    let here = std::env::current_dir().ok()?.canonicalize().ok()?;
    (here != real_top && here.starts_with(&real_top)).then(|| top.to_path_buf())
}
