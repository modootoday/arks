//! `init` in a repository that exists.
//!
//! Primary: <https://git-scm.com/docs/git-init>.

use crate::cmd::config::{Change, then};
use crate::error::{CliError, CliResult};
use std::path::Path;

/// Measured: `init` in a repository that is there takes the lock of its `config`, and ends
/// without it. git 2.56.1 says the first line three times, 2.43.0 once.
pub(super) fn refuse_without_lock(git_dir: &Path) -> CliResult<()> {
    let git_dir = git_dir
        .canonicalize()
        .unwrap_or_else(|_| git_dir.to_path_buf());
    let config = arks_config::ConfigFile::at(git_dir.join("config"));
    match Change::of_settings(&config) {
        Err(CliError::Exit(255, why)) => {
            let next =
                format!("{why}\n{why}\nfatal: could not set 'core.repositoryformatversion' to '0'");
            Err(then(CliError::Exit(255, why), 128, &next))
        }
        _ => Ok(()),
    }
}
