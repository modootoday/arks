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
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The attribute files of a repository, each directory read once.
pub(crate) struct FileKinds {
    /// The work tree, if there is one, and the directory of the repository.
    place: Option<(Option<PathBuf>, PathBuf)>,
    directories: Mutex<HashMap<String, Arc<Attributes>>>,
}

impl FileKinds {
    pub(crate) fn new(repo: Option<&Repository>) -> Self {
        let place = repo.map(|repo| {
            let work = repo.work_tree().map(Path::to_path_buf);
            (work, repo.common_dir().to_path_buf())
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
            // Without a work tree there are `info/attributes` and `core.attributesFile`.
            let in_work = |name: &str| std::fs::read_to_string(work.as_ref()?.join(name)).ok();
            let top = work.as_ref().unwrap_or(common);
            let read = Arc::new(Attributes::load_with(top, common, path, &in_work));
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
