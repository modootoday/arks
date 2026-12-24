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
        Ok(found) if found.is_dir() && only_directories(path) => {
            remove_directories(path);
        }
        _ => {}
    }
    Ok(())
}

/// Whether there is nothing but directories below `dir`. A `.git` among them is a repository,
/// and one that cannot be read may hold anything.
fn only_directories(dir: &Path) -> bool {
    let Ok(mut entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.all(|entry| {
        entry.is_ok_and(|entry| {
            entry.file_name() != ".git"
                && entry.file_type().is_ok_and(|found| found.is_dir())
                && only_directories(&entry.path())
        })
    })
}

/// A file that came in the meantime stays.
fn remove_directories(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|found| found.is_dir()) {
            remove_directories(&entry.path());
        }
    }
    let _ = fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_go_only_when_there_is_nothing_else() {
        let tmp = tempfile::TempDir::new().unwrap();
        let place = tmp.path().join("m");
        fs::create_dir_all(place.join("a/b")).unwrap();
        fs::write(place.join("file"), "new").unwrap();
        for_a_file(&place).unwrap();
        assert!(place.join("a/b").is_dir());
        fs::remove_file(place.join("file")).unwrap();
        fs::create_dir(place.join("a/.git")).unwrap();
        for_a_file(&place).unwrap();
        assert!(place.join("a/b").is_dir());
        fs::remove_dir(place.join("a/.git")).unwrap();
        for_a_file(&place).unwrap();
        assert!(!place.exists());
    }
}
