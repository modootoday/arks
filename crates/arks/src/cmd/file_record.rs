//! Whether the file of an index entry was changed, by what the index knows of it.

use super::config::bool_value;
use super::shared::{TrustedModes, file_mode, index_file_mtime};
use crate::error::{CliError, CliResult};
use crate::util::settings;
use arks_config::ConfigSet;
use arks_index::{IndexEntry, RecordFields};
use arks_repo::Repository;
use std::fs;

/// What the index says of its files without a look at their contents.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FileRecords {
    fields: RecordFields,
    trusted: TrustedModes,
    index_seconds: u32,
}

impl FileRecords {
    /// To be asked for before the index is read.
    pub(crate) fn load(repo: &Repository) -> CliResult<Self> {
        let settings = settings(repo);
        Ok(Self {
            fields: fields(&settings)?,
            trusted: TrustedModes::by(&settings),
            index_seconds: index_file_mtime(repo).map_or(0, |(seconds, _)| seconds),
        })
    }

    /// Whether `file` is the unchanged file of `entry`. One from the second in which the index
    /// was written can have an edit that does not show: its content has to be compared.
    /// Cite: <https://git-scm.com/docs/racy-git>
    pub(crate) fn hold(&self, entry: &IndexEntry, file: &fs::Metadata) -> bool {
        self.is_older(entry) && self.fit(entry, file)
    }

    /// Whether `file` looks like the file of `entry`, which says nothing of an edit from the
    /// second in which the index was written.
    pub(crate) fn fit(&self, entry: &IndexEntry, file: &fs::Metadata) -> bool {
        self.fields.fit(entry, file)
    }

    /// Whether the mode of `file` is the one of `entry`, where the mode counts.
    pub(crate) fn same_mode(&self, entry: &IndexEntry, file: &fs::Metadata) -> bool {
        !self.trusted.execute || file_mode(file) == entry.mode
    }

    /// Whether the size and the time of `file` are those of `entry`: all that there is where
    /// files have no numbers.
    pub(crate) fn fit_without_number(entry: &IndexEntry, file: &fs::Metadata) -> bool {
        RecordFields::new(false, Some("minimal")).fit(entry, file)
    }

    /// Whether `file` has another size than was recorded for `entry`: an edit, also when only the
    /// line ends differ. An entry without a time was made without a look at its file, and a size
    /// of 0 can stand for one that is not known.
    pub(crate) fn has_other_size(entry: &IndexEntry, file: &fs::Metadata) -> bool {
        let is_recorded = entry.mtime_sec != 0 && entry.size != 0;
        let is_regular = entry.mode & 0o170_000 == 0o100_000 && file.is_file();
        // The index holds the size "truncated to 32-bit" (gitformat-index(5)).
        is_recorded && is_regular && entry.size != file.len() as u32
    }

    /// Whether the file of `entry` was recorded before the second in which the index was written.
    pub(crate) fn is_older(&self, entry: &IndexEntry) -> bool {
        entry.mtime_sec < self.index_seconds
    }

    /// `entry` with the record of `file`.
    pub(crate) fn renew(entry: IndexEntry, file: &fs::Metadata) -> IndexEntry {
        entry.recorded(file)
    }
}

/// By `core.trustCtime` and `core.checkStat`.
fn fields(config: &ConfigSet) -> CliResult<RecordFields> {
    let trust_ctime = is_ctime_trusted(config)?;
    let check_stat = config.get("core.checkstat");
    Ok(RecordFields::new(trust_ctime, check_stat.as_deref()))
}

/// `core.trustCtime`, "True by default" (git-config(1)). A value that is no boolean is an error,
/// as in git.
pub(crate) fn is_ctime_trusted(config: &ConfigSet) -> CliResult<bool> {
    let key = "core.trustctime";
    let Some(value) = config.get(key) else {
        return Ok(true);
    };
    bool_value(Some(&value))
        .ok_or_else(|| CliError::fatal(format!("bad boolean config value '{value}' for '{key}'")))
}
