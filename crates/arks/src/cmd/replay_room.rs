//! Room in the work tree for the files a replay adds.
//!
//! Cite: <https://git-scm.com/docs/git-checkout> (untracked and ignored files
//! in the way).

use crate::error::CliError;
use std::fs;
use std::path::Path;

pub(crate) fn would_be_overwritten(path: &str) -> CliError {
    CliError::Msg(format!("untracked path '{path}' would be overwritten"))
}

/// The first parent of `rel` in the work tree that is not a directory.
pub(crate) fn non_directory_parent<'a>(work: &Path, rel: &'a str) -> Option<&'a str> {
    for (i, _) in rel.match_indices('/') {
        match fs::symlink_metadata(work.join(&rel[..i])) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Some(&rel[..i]),
            Err(_) => return None,
        }
    }
    None
}

/// Room in the work tree for a new path. As in Git, tracked and ignored files
/// give way to it, an untracked file does not.
pub(crate) struct Room<'a, F: Fn(&str) -> bool> {
    work: &'a Path,
    tracked: F,
    /// `None`: an ignored file does not give way.
    ignore: Option<crate::cmd::ignore::Ignore>,
}

impl<'a, F: Fn(&str) -> bool> Room<'a, F> {
    pub(crate) fn new(work: &'a Path, tracked: F) -> Self {
        let ignore = Some(crate::cmd::ignore::Ignore::new(work));
        Self {
            work,
            tracked,
            ignore,
        }
    }

    /// Only tracked files give way.
    pub(crate) fn that_keeps_ignored(work: &'a Path, tracked: F) -> Self {
        Self {
            work,
            tracked,
            ignore: None,
        }
    }

    fn gives_way(&mut self, rel: &str) -> bool {
        (self.tracked)(rel)
            || self.ignore.as_mut().is_some_and(|ignore| {
                ignore
                    .matching_with_parents(rel, false)
                    .is_some_and(|m| m.excluded)
            })
    }

    /// The untracked file that a file at `path` would write over.
    pub(crate) fn untracked_in_the_way(&mut self, path: &str, submodule: bool) -> Option<String> {
        if let Some(parent) = non_directory_parent(self.work, path) {
            return (!self.gives_way(parent)).then(|| parent.to_owned());
        }
        let meta = fs::symlink_metadata(self.work.join(path)).ok()?;
        if meta.is_dir() {
            return if submodule {
                None
            } else {
                self.untracked_below(path)
            };
        }
        if self.gives_way(path) {
            return None;
        }
        // The same file under another case, on a file system that ignores case.
        let listed = on_disk_path(self.work, path);
        let same = listed.is_some_and(|p| p != path && (self.tracked)(&p));
        (!same).then(|| path.to_owned())
    }

    /// Something in the directory `dir` that gives no way.
    pub(crate) fn untracked_below(&mut self, dir: &str) -> Option<String> {
        let Ok(entries) = fs::read_dir(self.work.join(dir)) else {
            return Some(dir.to_owned());
        };
        for entry in entries {
            let Ok(name) = entry.map(|e| e.file_name()) else {
                return Some(dir.to_owned());
            };
            let Some(name) = name.to_str() else {
                return Some(dir.to_owned());
            };
            let rel = format!("{dir}/{name}");
            let is_dir = fs::symlink_metadata(self.work.join(&rel)).is_ok_and(|m| m.is_dir());
            if name == ".git" {
                return Some(dir.to_owned());
            }
            let found = if is_dir {
                self.untracked_below(&rel)
            } else {
                (!self.gives_way(&rel)).then_some(rel)
            };
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// Leave `dir` when the command was started in it: the rest of it runs in the work tree.
    fn step_out_of(&self, dir: &Path) {
        let start = std::env::current_dir().and_then(fs::canonicalize);
        let is_inside =
            start.is_ok_and(|start| fs::canonicalize(dir).is_ok_and(|dir| start.starts_with(dir)));
        if is_inside && self.work.is_absolute() {
            let _ = std::env::set_current_dir(self.work);
        }
    }

    /// Take away what gives way: a file where a directory has to be, a
    /// directory where a file has to be.
    pub(crate) fn make(&mut self, path: &str, submodule: bool) {
        if let Some(parent) = non_directory_parent(self.work, path) {
            if self.gives_way(parent) {
                let _ = fs::remove_file(self.work.join(parent));
            }
            return;
        }
        let abs = self.work.join(path);
        if !submodule
            && fs::symlink_metadata(&abs).is_ok_and(|m| m.is_dir())
            && self.untracked_below(path).is_none()
        {
            self.step_out_of(&abs);
            let _ = fs::remove_dir_all(&abs);
        }
    }
}

/// `rel` as its directories list it; `None` when a part is not listed.
fn on_disk_path(work: &Path, rel: &str) -> Option<String> {
    let mut dir = work.to_path_buf();
    let mut out: Vec<String> = Vec::new();
    for part in rel.split('/') {
        let names: Vec<String> = fs::read_dir(&dir)
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        let name = names.iter().find(|n| *n == part).or_else(|| {
            let lower = part.to_lowercase();
            names.iter().find(|n| n.to_lowercase() == lower)
        })?;
        dir.push(name);
        out.push(name.clone());
    }
    Some(out.join("/"))
}
