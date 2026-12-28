//! Changing a configuration file for another command than `config`.

use super::bytes::{to_bytes, to_text};
use super::loc::shown;
use crate::cmd::mail::plain_io;
use crate::error::{CliError, CliResult};
use arks_config::{ConfigFile, ConfigLock};
use std::path::Path;

/// Text of `path` for a caller that changes it and writes it back; empty if there is no
/// such file. A file that cannot be read as it is, is an error: writing back what was
/// understood of it would drop the rest.
pub(crate) fn read_to_edit(path: &Path) -> CliResult<String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(refused(path, &e.to_string())),
    };
    String::from_utf8(bytes).map_err(|e| {
        let valid = &e.as_bytes()[..e.utf8_error().valid_up_to()];
        let line = valid.iter().filter(|b| **b == b'\n').count() + 1;
        refused(path, &format!("line {line} is not valid UTF-8"))
    })
}

/// Text of `path` for [`Change`] and `config`, which write it with [`to_bytes`]: bytes that are
/// no UTF-8 are as they were then. Empty if there is no such file.
pub(crate) fn read_as_text(path: &Path) -> CliResult<String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(to_text(&bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(refused(path, &e.to_string())),
    }
}

fn refused(path: &Path, why: &str) -> CliError {
    CliError::fatal(format!(
        "cannot change {}: {why}; nothing was written",
        shown(path)
    ))
}

/// The `config` that all work trees of `repo` share, with the name that messages give to it.
pub(crate) fn shared_config(repo: &arks_repo::Repository) -> ConfigFile {
    let path = repo.common_dir().join("config");
    let place = crate::util::config_place().map(|place| place.config().clone());
    place
        .filter(|config| same_file(&config.path, &path))
        .unwrap_or_else(|| ConfigFile::at(path))
}

fn same_file(a: &Path, b: &Path) -> bool {
    let dir = |file: &Path| file.parent().and_then(|dir| dir.canonicalize().ok());
    a == b || (dir(a).is_some() && dir(a) == dir(b))
}

/// The refusal `why` of [`Change`] or of `config` as git's other commands end with it: `next`
/// is the line after it, `code` the exit code. Another error stays as it is.
pub(crate) fn then(why: CliError, code: u8, next: &str) -> CliError {
    match why {
        CliError::Exit(255, first) => CliError::Exit(code, format!("{first}\n{next}")),
        other => other,
    }
}

/// [`then`] for a command that changes a section as a whole, where git gives no reason.
pub(crate) fn then_for_a_section(why: CliError, code: u8, next: &str) -> CliError {
    match why {
        CliError::Exit(255, first) => {
            let first = first.rsplit_once(": ").map_or(&*first, |(first, _)| first);
            CliError::Exit(code, format!("{first}\n{next}"))
        }
        other => other,
    }
}

/// A configuration file under its lock: what [`Self::text`] gives is what no other command can
/// change until this is saved or dropped.
pub(crate) struct Change {
    lock: ConfigLock,
    text: String,
}

impl Change {
    /// Takes the lock of `file`, a file of the repository or the global one, and reads it.
    /// Without the lock this is git's first line and the exit code 255.
    pub(crate) fn of_settings(file: &ConfigFile) -> CliResult<Self> {
        Self::under(ConfigLock::behind_links(&file.path), file)
    }

    /// The same for a file that the command line names: the lock is that of just this path.
    pub(crate) fn of_named(file: &ConfigFile) -> CliResult<Self> {
        Self::under(ConfigLock::beside(&file.path), file)
    }

    fn under(lock: std::io::Result<ConfigLock>, file: &ConfigFile) -> CliResult<Self> {
        let lock = lock.map_err(|why| {
            let name = &file.shown;
            let why = plain_io(&why);
            CliError::Exit(
                255,
                format!("error: could not lock config file {name}: {why}"),
            )
        })?;
        let text = read_as_text(&file.path)?;
        Ok(Self { lock, text })
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Writes `text` into the file and gives the lock back.
    pub(crate) fn save(self, text: &str) -> CliResult<()> {
        Ok(self.lock.write(&to_bytes(text))?)
    }

    /// Puts `text` in the place of the file. With `durable` it is on the disk before that.
    pub(crate) fn save_by_rename(self, text: &str, durable: bool) -> CliResult<()> {
        Ok(self.lock.durable(durable).replace(&to_bytes(text))?)
    }
}
