//! Reading a file that is about to be changed and written back.

use super::loc::shown;
use crate::error::{CliError, CliResult};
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

fn refused(path: &Path, why: &str) -> CliError {
    CliError::fatal(format!(
        "cannot change {}: {why}; nothing was written",
        shown(path)
    ))
}
