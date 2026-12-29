//! The mode that the index holds for a path, also while its sides are in conflict, and the file of
//! a link where the disk has none.

use crate::cmd::shared::{TrustedModes, effective_file_mode};
use crate::error::CliResult;
use arks_index::IndexEntry;
use arks_repo::Repository;
use std::fs::{self, Metadata};
use std::path::Path;

/// The mode that `entries`, which are sorted, hold for `path`. In a conflict it is that of our
/// side, and without one the first that is there.
pub(crate) fn mode_before(entries: &[IndexEntry], path: &str) -> Option<u32> {
    let start = entries.partition_point(|e| e.path.as_str() < path);
    let sides = || entries[start..].iter().take_while(|e| e.path == path);
    let ours = sides().find(|e| matches!(e.stage(), 0 | 2));
    ours.or_else(|| sides().next()).map(|e| e.mode)
}

/// Whether the plain file `file` stands for the link that `entry` records: where the disk has no
/// links, a checkout leaves a file with the target. Its content tells whether it was edited.
/// Cite: `core.symlinks` in <https://git-scm.com/docs/git-config>
pub(crate) fn stands_for_a_link(repo: &Repository, entry: &IndexEntry, file: &Metadata) -> bool {
    let before = Some(entry.mode);
    entry.mode == 0o120000
        && file.is_file()
        && (!cfg!(unix)
            || effective_file_mode(file, before, TrustedModes::of(repo), None) == 0o120000)
}

/// Put a link to `target` at `place`, where nothing is: a plain file with the target where the
/// disk has no links.
/// Cite: `core.symlinks` in <https://git-scm.com/docs/git-config>
pub(crate) fn write_link(repo: &Repository, place: &Path, target: &[u8]) -> CliResult<()> {
    #[cfg(unix)]
    if TrustedModes::of(repo).links {
        use std::os::unix::ffi::OsStrExt;
        let target = std::ffi::OsStr::from_bytes(target);
        return Ok(std::os::unix::fs::symlink(target, place)?);
    }
    let _ = repo;
    Ok(fs::write(place, target)?)
}
