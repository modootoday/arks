//! Room for a file that a checkout writes.

use crate::error::RemoteError;
use std::fs;
use std::path::Path;

/// A symbolic link at `path` goes away, and so do directories without a file.
pub(super) fn for_a_file(path: &Path) -> Result<(), RemoteError> {
    match fs::symlink_metadata(path).map(|m| m.file_type()) {
        Ok(found) if found.is_symlink() => {
            fs::remove_file(path).map_err(|e| RemoteError::Msg(e.to_string()))?;
        }
        Ok(found) if found.is_dir() => remove_empty_directories(path),
        _ => {}
    }
    Ok(())
}

/// A file in them stays, as in git.
fn remove_empty_directories(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|found| found.is_dir()) {
            remove_empty_directories(&entry.path());
        }
    }
    let _ = fs::remove_dir(dir);
}
