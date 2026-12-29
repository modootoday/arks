//! The configuration files that `maintenance` changes, each under its lock.
//!
//! Primary: <https://git-scm.com/docs/git-maintenance>.

use crate::cmd::config::{Change, shared_config, then};
use crate::error::{CliError, CliResult};
use arks_config::ConfigFile;
use std::fs;
use std::path::Path;

/// The file with the list of repositories.
pub(super) enum RegisterFile {
    /// `--config-file`.
    Named(ConfigFile),
    Global(ConfigFile),
}

impl RegisterFile {
    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Named(file) | Self::Global(file) => &file.path,
        }
    }

    pub(super) fn change(&self) -> CliResult<Change> {
        if let Some(parent) = self.path().parent() {
            fs::create_dir_all(parent)?;
        }
        match self {
            Self::Named(file) => Change::of_named(file),
            Self::Global(file) => Change::of_settings(file),
        }
    }
}

pub(super) fn register_file(args: &[String]) -> CliResult<RegisterFile> {
    let named = |path: &str| RegisterFile::Named(ConfigFile::at(path.into()));
    let global = |path| RegisterFile::Global(ConfigFile::at(path));
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--config-file" {
            let p = args.get(i + 1).ok_or_else(|| {
                CliError::Usage("maintenance: --config-file requires a path".into())
            })?;
            return Ok(named(p));
        }
        if let Some(p) = a.strip_prefix("--config-file=") {
            return Ok(named(p));
        }
        if a == "--force" {
            i += 1;
            continue;
        }
        return Err(CliError::Usage(format!(
            "maintenance: unknown option {a:?}"
        )));
    }
    if let Ok(p) = std::env::var("GIT_CONFIG_GLOBAL")
        && !p.trim().is_empty()
    {
        return Ok(global(p.into()));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    Ok(global(home.join(".gitconfig")))
}

/// The lock of the shared `config` for a change of `maintenance.auto`.
pub(super) fn change_auto(repo: &arks_repo::Repository, value: &str) -> CliResult<Change> {
    let next = format!("fatal: could not set 'maintenance.auto' to '{value}'");
    Change::of_settings(&shared_config(repo)).map_err(|why| then(why, 128, &next))
}
