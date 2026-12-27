//! The file of `archive --output`.
//!
//! Cite: <https://git-scm.com/docs/git-archive> (`-o`). The file is written anew when it is
//! there, and it is opened before anything else is read: after a refusal it is empty, as
//! measured with git 2.43.0 and 2.56.1.

use crate::cmd::diff_cmd::cwd_prefix;
use crate::error::{CliError, CliResult};
use arks_repo::Repository;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

pub(super) enum Output {
    Standard,
    File(File),
}

impl Output {
    /// `repo` is the repository of the current directory. An empty name is the standard
    /// output, as with git 2.56.1; git 2.43.0 refuses it.
    pub(super) fn open(name: Option<&str>, repo: Option<&Repository>) -> CliResult<Self> {
        let Some(name) = name.filter(|name| !name.is_empty()) else {
            return Ok(Self::Standard);
        };
        let opened = File::create(name);
        opened.map(Self::File).map_err(|e| {
            let start = repo.and_then(Repository::work_tree).map(cwd_prefix);
            let shown = match start.filter(|start| !start.is_empty()) {
                Some(start) if !Path::new(name).has_root() => format!("{start}/{name}"),
                _ => name.to_string(),
            };
            let text = e.to_string();
            let reason = text.split(" (os error").next().unwrap_or(&text);
            CliError::fatal(format!("could not open '{shown}' for writing: {reason}"))
        })
    }

    pub(super) fn write(self, bytes: &[u8]) -> CliResult<()> {
        match self {
            Self::File(mut file) => file.write_all(bytes)?,
            Self::Standard => {
                let mut out = io::stdout().lock();
                out.write_all(bytes)?;
                out.flush()?;
            }
        }
        Ok(())
    }
}
