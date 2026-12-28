//! Another file in the place of an index, for this process only.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The newest one last. One may stand in for the file of another.
static STAND_IN: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());

/// While this lives, [`Repository::index_path`](crate::Repository::index_path)
/// gives the other file for the one index it was made for. The indexes of
/// other repositories and worktrees stay as they are.
#[must_use = "the index is itself again when the guard is dropped"]
pub struct IndexStandIn(());

impl IndexStandIn {
    pub fn new(index: PathBuf, instead: PathBuf) -> Self {
        let mut now = STAND_IN.lock().unwrap_or_else(|e| e.into_inner());
        now.push((index, instead));
        Self(())
    }
}

impl Drop for IndexStandIn {
    fn drop(&mut self) {
        let mut now = STAND_IN.lock().unwrap_or_else(|e| e.into_inner());
        now.pop();
    }
}

pub(crate) fn instead_of(index: &Path) -> Option<PathBuf> {
    let now = STAND_IN.lock().unwrap_or_else(|e| e.into_inner());
    let mut found = None;
    for (from, to) in now.iter() {
        if from.as_path() == found.unwrap_or(index) {
            found = Some(to.as_path());
        }
    }
    found.map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_file_stands_in_for_another_that_stands_in() {
        let [index, lock, copy, other] =
            ["/r/index", "/r/lock", "/r/copy", "/o/index"].map(PathBuf::from);
        let first = IndexStandIn::new(index.clone(), lock.clone());
        assert_eq!(instead_of(&index), Some(lock.clone()));
        let second = IndexStandIn::new(lock.clone(), copy.clone());
        assert_eq!(instead_of(&index), Some(copy));
        assert_eq!(instead_of(&other), None);
        drop(second);
        assert_eq!(instead_of(&index), Some(lock));
        drop(first);
        assert_eq!(instead_of(&index), None);
    }
}
