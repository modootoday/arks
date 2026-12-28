//! What changed directly below the root of the work tree.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// The entries of the root, so that a change there is reported by name and does not force a
/// rescan of the whole tree.
#[derive(Debug, Default)]
pub(super) struct RootFileSnapshot {
    entries: BTreeMap<String, RootEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RootEntry {
    /// What changes inside has records of its own.
    Dir,
    File {
        kind: u8,
        size: u64,
        mtime_ns: u128,
    },
}

impl RootFileSnapshot {
    pub(super) fn capture(work_tree: &Path) -> io::Result<Self> {
        let mut entries = BTreeMap::new();
        for entry in fs::read_dir(work_tree)? {
            let entry = match entry {
                Ok(e) => e,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                continue;
            }
            let meta = match fs::symlink_metadata(entry.path()) {
                Ok(m) => m,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let ft = meta.file_type();
            if ft.is_dir() {
                entries.insert(name, RootEntry::Dir);
                continue;
            }
            let kind = if ft.is_symlink() {
                2u8
            } else if ft.is_file() {
                1u8
            } else {
                3u8
            };
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            entries.insert(
                name,
                RootEntry::File {
                    kind,
                    size: meta.len(),
                    mtime_ns,
                },
            );
        }
        Ok(Self { entries })
    }

    /// The paths below the root that changed since the last call, a directory with `/` at its
    /// end: each entry that looks different, and each that a record of the watcher names.
    ///
    /// The records of one change can come in two drains. The entry then looks as it did in the
    /// first, and only its name tells what the second is about.
    pub(super) fn changed_paths(
        &mut self,
        work_tree: &Path,
        named: &BTreeSet<String>,
    ) -> io::Result<BTreeSet<String>> {
        let old = std::mem::replace(self, Self::capture(work_tree)?).entries;
        let mut changed = BTreeSet::new();
        for name in old.keys().chain(self.entries.keys()).chain(named) {
            let states = [old.get(name), self.entries.get(name)];
            if states[0] == states[1] && !named.contains(name) {
                continue;
            }
            if states == [None, None] {
                // Either it came and went, or this is another spelling of an entry.
                match fs::symlink_metadata(work_tree.join(name)) {
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                    Ok(_) => return Err(io::Error::other("a name that the root does not list")),
                }
                changed.insert(name.clone());
            }
            for state in states.into_iter().flatten() {
                changed.insert(match state {
                    RootEntry::Dir => format!("{name}/"),
                    RootEntry::File { .. } => name.clone(),
                });
            }
        }
        Ok(changed)
    }
}
