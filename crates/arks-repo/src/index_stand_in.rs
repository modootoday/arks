//! Another file in the place of an index, for this process only.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

static STAND_IN: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);

/// While this lives, [`Repository::index_path`](crate::Repository::index_path)
/// gives the other file for the one index it was made for. The indexes of
/// other repositories and worktrees stay as they are.
#[must_use = "the index is itself again when the guard is dropped"]
pub struct IndexStandIn(());

impl IndexStandIn {
    pub fn new(index: PathBuf, instead: PathBuf) -> Self {
        *STAND_IN.lock().unwrap_or_else(|e| e.into_inner()) = Some((index, instead));
        Self(())
    }
}

impl Drop for IndexStandIn {
    fn drop(&mut self) {
        *STAND_IN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub(crate) fn instead_of(index: &Path) -> Option<PathBuf> {
    let now = STAND_IN.lock().unwrap_or_else(|e| e.into_inner());
    now.as_ref()
        .filter(|(from, _)| from == index)
        .map(|(_, to)| to.clone())
}
