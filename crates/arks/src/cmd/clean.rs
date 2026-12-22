//! The removal half of `clean`: what is deleted, what is skipped, and the
//! lines printed for it.
//!
//! A nested repository or a linked worktree keeps its files unless `-f` is
//! given twice (git-clean(1), <https://git-scm.com/docs/git-clean>).

use crate::cmd::diffcore::emit::quote_path;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Whether `dir` is the work tree of a repository of its own: it holds a
/// `.git` directory, or a `.git` file naming one (linked worktree, submodule
/// checkout). An empty or broken `.git` does not count.
fn holds_repository(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    let Ok(meta) = fs::metadata(&dot_git) else {
        return false;
    };
    if meta.is_file() && fs::File::open(&dot_git).is_err() {
        // What the file names is unknown, so the directory is kept.
        return true;
    }
    (meta.is_dir() || meta.is_file()) && arks_repo::discover(&dot_git).is_ok()
}

/// Deletes the paths `clean` has selected, or names them with `-n`.
pub(crate) struct Remover {
    pub(crate) dry_run: bool,
    pub(crate) quiet: bool,
    /// `-ff`: nested repositories are deleted too.
    pub(crate) nested_repositories: bool,
    /// The directory the command runs in, which is never deleted.
    pub(crate) current_dir: PathBuf,
    /// A path could not be deleted; `clean` then exits 1.
    pub(crate) failed: bool,
}

impl Remover {
    /// Delete `path`, printed as `shown`.
    pub(crate) fn remove(&mut self, path: &Path, shown: &str) {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return;
        };
        let gone = if meta.is_dir() {
            self.remove_dir(path, shown)
        } else {
            self.attempt(shown, || fs::remove_file(path))
        };
        if gone {
            self.report(shown);
        }
    }

    /// Delete a directory and what is below it. `false` when something in it
    /// stays; the parts that did go are then reported one by one.
    fn remove_dir(&mut self, dir: &Path, shown: &str) -> bool {
        if !self.nested_repositories && holds_repository(dir) {
            if !self.quiet {
                let verb = if self.dry_run {
                    "Would skip"
                } else {
                    "Skipping"
                };
                println!("{verb} repository {}", quote_path(shown));
            }
            return false;
        }
        let Ok(names) = fs::read_dir(dir).and_then(|entries| {
            entries
                .map(|e| e.map(|e| e.file_name()))
                .collect::<io::Result<Vec<_>>>()
        }) else {
            // An empty directory goes even when it cannot be read.
            return self.attempt(shown, || fs::remove_dir(dir));
        };
        let mut all_gone = true;
        let mut removed = Vec::new();
        for name in names {
            let path = dir.join(&name);
            let child = format!("{}/{}", shown.trim_end_matches('/'), name.to_string_lossy());
            let gone = match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => self.remove_dir(&path, &child),
                Ok(_) => self.attempt(&child, || fs::remove_file(&path)),
                Err(e) => self.warn(&child, &e),
            };
            if gone {
                removed.push(child);
            } else {
                all_gone = false;
            }
        }
        if all_gone && dir == self.current_dir {
            println!(
                "{} to remove current working directory",
                if self.dry_run {
                    "Would refuse"
                } else {
                    "Refusing"
                }
            );
            all_gone = false;
        }
        let gone = all_gone && self.attempt(shown, || fs::remove_dir(dir));
        if !gone {
            for path in &removed {
                self.report(path);
            }
        }
        gone
    }

    /// Run `delete` unless this is a dry run; a failure is a warning.
    fn attempt(&mut self, shown: &str, delete: impl FnOnce() -> io::Result<()>) -> bool {
        if self.dry_run {
            return true;
        }
        match delete() {
            Ok(()) => true,
            Err(e) => self.warn(shown, &e),
        }
    }

    fn warn(&mut self, shown: &str, e: &io::Error) -> bool {
        self.failed = true;
        let text = e.to_string();
        let reason = text.split(" (os error").next().unwrap_or(&text);
        eprintln!("warning: failed to remove {}: {reason}", quote_path(shown));
        false
    }

    fn report(&self, shown: &str) {
        if !self.quiet {
            let verb = if self.dry_run {
                "Would remove"
            } else {
                "Removing"
            };
            println!("{verb} {}", quote_path(shown));
        }
    }
}
