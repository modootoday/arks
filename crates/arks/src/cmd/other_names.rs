//! Names that are not UTF-8. arks keeps a name as text, so it cannot store one of these yet; it
//! says so and does not leave the file out.
//!
//! Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corequotePath>.

use crate::cmd::diffcore::emit::quote_bytes;
use crate::error::{CliError, CliResult};
use std::path::{Path, PathBuf};

/// Refuse `paths`, found in the work tree `work`, when one stands for a file with such a name.
pub(crate) fn refuse(work: &Path, paths: &[String]) -> CliResult<()> {
    // The walk puts this character in the place of each byte that is not UTF-8.
    let marked = paths
        .iter()
        .filter(|path| path.contains(char::REPLACEMENT_CHARACTER));
    for path in marked {
        if let Some(found) = on_disk(work, path) {
            return Err(CliError::fatal(format!(
                "arks cannot store a name that is not UTF-8, yet: {}",
                quoted(&found)
            )));
        }
    }
    Ok(())
}

/// `path` as the disk has it, or `None` when every part of it is UTF-8 there.
fn on_disk(work: &Path, path: &str) -> Option<PathBuf> {
    let mut found = PathBuf::new();
    let mut other = false;
    for part in path.split('/').filter(|part| !part.is_empty()) {
        let entries = std::fs::read_dir(work.join(&found)).ok()?;
        let name = entries
            .filter_map(|entry| Some(entry.ok()?.file_name()))
            .find(|name| name.to_str().is_none() && name.to_string_lossy() == part);
        other |= name.is_some();
        found.push(name.unwrap_or_else(|| part.into()));
    }
    other.then_some(found)
}

fn quoted(path: &Path) -> String {
    let parts = path.iter().map(|part| part.as_encoded_bytes());
    quote_bytes(&parts.collect::<Vec<_>>().join(&b'/'))
}

/// The arguments of the command, or the refusal of one that is not UTF-8.
pub(crate) fn arguments() -> CliResult<Vec<String>> {
    let text = |arg: std::ffi::OsString| {
        arg.into_string().map_err(|arg| {
            CliError::fatal(format!(
                "arks cannot take an argument that is not UTF-8, yet: {}",
                quote_bytes(arg.as_encoded_bytes())
            ))
        })
    };
    std::env::args_os().skip(1).map(text).collect()
}
