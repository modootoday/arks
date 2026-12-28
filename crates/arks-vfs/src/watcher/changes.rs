//! What the records of a watcher add up to until it is drained.

use std::collections::BTreeSet;

/// The directories that changed, the entries of the root that records name, and whether
/// records were lost.
pub(crate) type Drained = (Vec<String>, bool, BTreeSet<String>);

#[derive(Debug, Clone, Default)]
pub(crate) struct Changes {
    dirs: BTreeSet<String>,
    root_names: BTreeSet<String>,
    is_overflow: bool,
}

impl Changes {
    /// A record names the entry `rel`; the root itself is the empty name.
    pub(crate) fn mark_entry(&mut self, rel: &str) {
        let parent = rel.rsplit_once('/').map_or("", |(parent, _)| parent);
        self.dirs.insert(parent.to_string());
        if !rel.is_empty() && !rel.contains('/') {
            self.root_names.insert(rel.to_string());
        }
    }

    pub(crate) fn mark_dir(&mut self, rel: &str) {
        self.dirs.insert(rel.to_string());
    }

    /// Records were lost: everything has to be looked at.
    pub(crate) fn mark_overflow(&mut self) {
        self.is_overflow = true;
        self.mark_dir("");
    }

    pub(crate) fn drain(&mut self) -> Drained {
        let all = std::mem::take(self);
        (
            all.dirs.into_iter().collect(),
            all.is_overflow,
            all.root_names,
        )
    }
}

pub(crate) fn is_git_internal_path(rel: &str) -> bool {
    rel.split('/').any(|seg| seg == ".git")
}
