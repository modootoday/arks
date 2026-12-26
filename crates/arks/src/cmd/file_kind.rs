//! Whether a file is text or binary for the commands that show lines of it.
//!
//! The attribute `diff` decides: unset (`-diff`, also from the macro `binary`) is binary, set is
//! text, and a driver is binary with `diff.<driver>.binary`. Without it a NUL byte decides.
//!
//! Cite: <https://git-scm.com/docs/gitattributes> ("Marking files as binary"),
//! <https://git-scm.com/docs/git-grep> (`-I`, `-a`).

use crate::cmd::attr::{AttrValue, Attributes};
use arks_repo::Repository;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The attribute files of a repository, each directory read once.
pub(crate) struct FileKinds {
    /// The work tree and the directory of the repository; without a work tree nothing is said.
    place: Option<(PathBuf, PathBuf)>,
    directories: Mutex<HashMap<String, Arc<Attributes>>>,
}

impl FileKinds {
    pub(crate) fn new(repo: Option<&Repository>) -> Self {
        let place = repo.and_then(|repo| {
            let work = repo.work_tree()?;
            Some((work.to_path_buf(), repo.common_dir().to_path_buf()))
        });
        Self {
            place,
            directories: Mutex::default(),
        }
    }

    /// What the attributes say about `path` (from the top of the work tree): binary or not;
    /// `None` leaves it to the content.
    pub(crate) fn binary(&self, path: &str) -> Option<bool> {
        let (work, common) = self.place.as_ref()?;
        let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
        let known = || self.directories.lock().unwrap_or_else(|e| e.into_inner());
        let found = known().get(directory).cloned();
        let attributes = found.unwrap_or_else(|| {
            let read = Arc::new(Attributes::load(work, common, path));
            known().insert(directory.to_string(), Arc::clone(&read));
            read
        });
        match attributes.for_path(path).get("diff")? {
            AttrValue::Unset => Some(true),
            AttrValue::Set => Some(false),
            AttrValue::Value(driver) => arks_config::ConfigSet::load(Some(common))
                .get_bool(&format!("diff.{driver}.binary")),
            _ => None,
        }
    }
}
