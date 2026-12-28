//! Which refs get an entry in a reflog when they move.
//!
//! Cite: `core.logAllRefUpdates` in git-config(1), <https://git-scm.com/docs/git-config>.

use super::log_path_for_ref;
use crate::error::{CliError, CliResult};
use arks_config::{ConfigPlace, ConfigSet, parse_bool};
use arks_repo::Repository;

/// What `core.logAllRefUpdates` asks for. Read once for all refs that a command moves.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeptLogs {
    /// `false`, and a bare repository without the setting: only the logs that exist.
    Existing,
    /// `true`, and a repository with a work tree: `HEAD`, branches, remote-tracking branches
    /// and notes.
    Usual,
    /// `always`: every ref.
    All,
}

impl KeptLogs {
    pub(crate) fn of(repo: &Repository) -> CliResult<Self> {
        const KEY: &str = "core.logallrefupdates";
        let place = ConfigPlace::whole(repo.git_dir());
        let settings = ConfigSet::read(Some(&place))
            .unwrap_or_else(|_| ConfigSet::load(Some(repo.common_dir())));
        let usual = match settings.get(KEY) {
            Some(value) if value.eq_ignore_ascii_case("always") => return Ok(Self::All),
            Some(value) => parse_bool(&value).ok_or_else(|| {
                CliError::fatal(format!("bad boolean config value '{value}' for '{KEY}'"))
            })?,
            None => !repo.is_bare(),
        };
        Ok(if usual { Self::Usual } else { Self::Existing })
    }

    /// Whether the ref `name` gets an entry: a log that exists gets every entry.
    pub(crate) fn takes(self, repo: &Repository, name: &str) -> bool {
        self.asks_for(name) || has_log(repo, name)
    }

    /// Whether the setting makes a log for the ref `name`.
    fn asks_for(self, name: &str) -> bool {
        let usual = ["refs/heads/", "refs/remotes/", "refs/notes/"];
        match self {
            Self::Existing => false,
            Self::Usual => name == "HEAD" || usual.iter().any(|kind| name.starts_with(kind)),
            Self::All => true,
        }
    }
}

fn has_log(repo: &Repository, name: &str) -> bool {
    log_path_for_ref(repo, name).is_file()
}
