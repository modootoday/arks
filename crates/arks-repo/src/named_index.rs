//! `GIT_INDEX_FILE`, which names the index of the repository that a command works on.
//!
//! That is the one it was started in, or a new one that it makes. Another one that it opens
//! on the way, such as a submodule, keeps its own index.
//! Cite: <https://git-scm.com/docs/git#Documentation/git.txt-GITINDEXFILE>.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

static WORKED_ON: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Let `GIT_INDEX_FILE` count for the repository `git_dir`, when it is the first one that
/// this process opens for a command.
pub fn index_file_for_started_in(git_dir: &Path) {
    let mut worked_on = WORKED_ON.lock().unwrap_or_else(|e| e.into_inner());
    if worked_on.is_empty() {
        worked_on.push(git_dir.to_path_buf());
    }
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
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let here = real(git_dir);
    let worked_on = WORKED_ON.lock().unwrap_or_else(|e| e.into_inner());
    let counts = worked_on.iter().any(|dir| real(dir) == here);
    counts.then(|| work_tree.map_or_else(|| PathBuf::from(&named), |root| root.join(&named)))
}
