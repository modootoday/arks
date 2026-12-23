//! Whether `git mv` may move to a name.
//!
//! Primary: <https://git-scm.com/docs/git-mv> (`-f`).

use std::path::Path;

/// Why a source does not go to a name that is taken. `-f` replaces a file with a file.
pub(crate) fn refuse_taken(directory: bool, force: bool) -> Option<&'static str> {
    match (directory, force) {
        (true, _) => Some("destination already exists"),
        (false, false) => Some("destination exists"),
        (false, true) => None,
    }
}

/// Whether something is at `path`. A link counts by itself, also when it leads nowhere.
pub(crate) fn is_taken(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}
