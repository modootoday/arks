//! `GIT_INDEX_FILE` and `GIT_COMMON_DIR`, which name parts of the repository that a command
//! works on.
//!
//! That is the one it was started in, or a new one that it makes. Another one that it opens
//! on the way, such as a submodule, keeps its own index and common directory.
//! Cite: <https://git-scm.com/docs/git#Documentation/git.txt-GITINDEXFILE>.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

static WORKED_ON: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Let the two variables count for the repository `git_dir`, when it is the first one that
/// this process opens for a command.
pub fn index_file_for_started_in(git_dir: &Path) {
    let mut worked_on = WORKED_ON.lock().unwrap_or_else(|e| e.into_inner());
    if worked_on.is_empty() {
        worked_on.push(git_dir.to_path_buf());
    }
}

/// Whether `GIT_COMMON_DIR` counts for the repository `git_dir`: it does until a command has
/// opened its repository, and then only for that one.
pub(crate) fn common_dir_counts_for(git_dir: &Path) -> bool {
    let worked_on = WORKED_ON.lock().unwrap_or_else(|e| e.into_inner());
    worked_on
        .first()
        .is_none_or(|dir| real(dir) == real(git_dir))
}

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Let `GIT_INDEX_FILE` count for the repository `git_dir` too, which the command makes.
pub fn index_file_for_made(git_dir: &Path) {
    let mut worked_on = WORKED_ON.lock().unwrap_or_else(|e| e.into_inner());
    worked_on.push(git_dir.to_path_buf());
}

/// The index that `GIT_INDEX_FILE` names for the repository `git_dir`. A relative name
/// starts at the top of the work tree.
pub(crate) fn of(git_dir: &Path, work_tree: Option<&Path>) -> Option<PathBuf> {
    let named = std::env::var_os("GIT_INDEX_FILE").filter(|v| !v.is_empty())?;
    let here = real(git_dir);
    let worked_on = WORKED_ON.lock().unwrap_or_else(|e| e.into_inner());
    let counts = worked_on.iter().any(|dir| real(dir) == here);
    counts.then(|| work_tree.map_or_else(|| PathBuf::from(&named), |root| root.join(&named)))
}
