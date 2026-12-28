//! Loose ref file content parse/format.

use crate::RefsError;
use crate::target::RefTarget;
use arks_oid::Oid;
use std::path::{Path, PathBuf};

/// Map a validated refname to a path under `git_dir`.
pub fn ref_file_path(git_dir: &Path, name: &str) -> PathBuf {
    git_dir.join(name)
}

/// Read a single ref file into a [`RefTarget`] (no symref follow).
pub fn parse_ref_contents(bytes: &[u8]) -> Result<RefTarget, RefsError> {
    let text = std::str::from_utf8(bytes).map_err(|_| RefsError::Corrupt("non-utf8 ref".into()))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(RefsError::Corrupt("empty ref file".into()));
    }
    if let Some(rest) = trimmed.strip_prefix("ref: ") {
        let target = rest.trim();
        if target.is_empty() {
            return Err(RefsError::Corrupt("empty symref target".into()));
        }
        return Ok(RefTarget::Symbolic(target.to_string()));
    }
    let oid = Oid::from_hex(trimmed).map_err(|e| RefsError::Corrupt(format!("bad oid: {e}")))?;
    Ok(RefTarget::Direct(oid))
}

/// Read loose ref at `path` if present.
pub fn read_loose_at(path: &Path) -> Result<Option<RefTarget>, RefsError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(parse_ref_contents(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // `a/b` when `a` is a ref.
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => Ok(None),
        // `a` when there is a ref `a/b`, or when a directory stayed behind. Windows calls this
        // "access denied", so the error does not tell.
        Err(_) if path.is_dir() => Ok(None),
        Err(e) => Err(RefsError::Io(e.to_string())),
    }
}

/// Make room for the ref or the log `path` where only empty directories stand. A directory that holds
/// something stays, and so does everything in it. A link is not a directory.
pub fn remove_empty_directories(path: &Path) {
    if !std::fs::symlink_metadata(path).is_ok_and(|found| found.is_dir()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_empty_directories(&entry.path());
        }
    }
    let _ = std::fs::remove_dir(path);
}

pub fn format_direct(oid: &Oid) -> String {
    format!("{}\n", oid.to_hex())
}

pub fn format_symbolic(target: &str) -> String {
    format!("ref: {target}\n")
}

#[cfg(test)]
mod loose_tests {
    use super::*;
    use arks_oid::Oid;

    #[test]
    fn a_directory_or_a_name_below_a_file_is_no_loose_ref() {
        let dir = tempfile::TempDir::new().unwrap();
        let (file, broken) = (dir.path().join("file"), dir.path().join("broken"));
        std::fs::write(&file, "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391\n").unwrap();
        std::fs::write(&broken, "nonsense\n").unwrap();
        assert_eq!(read_loose_at(dir.path()).unwrap(), None);
        assert_eq!(read_loose_at(&file.join("below")).unwrap(), None);
        assert!(read_loose_at(&file).unwrap().is_some());
        assert!(read_loose_at(&broken).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn empty_directories_are_removed_and_links_are_not() {
        let dir = tempfile::TempDir::new().unwrap();
        let (place, other) = (dir.path().join("place"), dir.path().join("other"));
        std::fs::create_dir_all(place.join("a/b")).unwrap();
        remove_empty_directories(&place);
        assert!(!place.exists());
        std::fs::create_dir_all(other.join("empty")).unwrap();
        std::os::unix::fs::symlink(&other, &place).unwrap();
        remove_empty_directories(&place);
        assert!(place.is_symlink() && other.join("empty").exists());
    }

    #[test]
    fn bare_oid_vs_symref() {
        let o = Oid::from_hex("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391").unwrap();
        assert_eq!(
            parse_ref_contents(o.to_hex().as_bytes()).unwrap(),
            RefTarget::Direct(o)
        );
        assert_eq!(
            parse_ref_contents(b"ref: refs/heads/main\n").unwrap(),
            RefTarget::Symbolic("refs/heads/main".into())
        );
    }
}
