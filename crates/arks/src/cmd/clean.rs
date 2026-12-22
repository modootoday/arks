//! What `clean` deletes: the choice of paths, their removal, and the lines
//! printed for both.
//!
//! [`Selection`] is the only place that decides whether a path may go. A
//! directory is deleted as a whole only when nothing below it has to stay;
//! otherwise the paths in it are selected one by one. A nested repository or
//! a linked worktree keeps its files unless `-f` is given twice.
//! Primary: git-clean(1), <https://git-scm.com/docs/git-clean>.

use crate::cmd::diffcore::emit::quote_path;
use crate::cmd::ignore::Ignore;
use arks_index::IndexEntry;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The options that select paths.
pub(crate) struct Selection<'a> {
    pub(crate) work: &'a Path,
    /// What an ignored file is; with `-x` only the `-e` patterns.
    pub(crate) rules: Ignore,
    /// `-X`: delete the ignored files and nothing else. Otherwise they stay.
    pub(crate) only_ignored: bool,
    /// `-d`, or any pathspec: untracked directories are deleted.
    pub(crate) directories: bool,
    /// `-ff`: nested repositories are deleted too.
    pub(crate) nested_repositories: bool,
    /// Work-tree-relative paths; an empty one selects everything, and one
    /// with a trailing `/` only a directory.
    pub(crate) specs: Vec<String>,
}

/// The kinds of untracked paths found below a directory.
#[derive(Clone, Copy, Debug, Default)]
struct Found {
    ignored: bool,
    plain: bool,
}

impl Found {
    fn add(&mut self, other: Found) {
        self.ignored |= other.ignored;
        self.plain |= other.plain;
    }
}

/// The index, as `clean` asks about it.
struct Tracked<'a> {
    paths: HashSet<&'a str>,
    directories: HashSet<&'a str>,
    submodules: HashSet<&'a str>,
}

impl<'a> Tracked<'a> {
    fn new(entries: &'a [IndexEntry]) -> Self {
        let mut tracked = Self {
            paths: HashSet::new(),
            directories: HashSet::new(),
            submodules: HashSet::new(),
        };
        for e in entries {
            let path = e.path.as_str();
            tracked.paths.insert(path);
            if e.mode == 0o160000 {
                tracked.submodules.insert(path);
            }
            let mut end = path.len();
            while let Some(i) = path[..end].rfind('/') {
                if !tracked.directories.insert(&path[..i]) {
                    break;
                }
                end = i;
            }
        }
        tracked
    }
}

impl Selection<'_> {
    /// The paths to delete, relative to the work tree and sorted; those of
    /// directories end with `/`.
    pub(crate) fn paths(&mut self, entries: &[IndexEntry]) -> Vec<String> {
        let tracked = Tracked::new(entries);
        let mut out = Vec::new();
        self.visit(&tracked, "", false, &mut out);
        // A directory in the place of a tracked file belongs to that change.
        out.retain(|p| !tracked.paths.contains(p.trim_end_matches('/')));
        out.sort();
        out
    }

    /// Whether a pathspec names `rel` or a directory above it.
    fn selects(&self, rel: &str, is_dir: bool) -> bool {
        self.specs.iter().any(|s| {
            let name = s.trim_end_matches('/');
            s.is_empty() || is_below(rel, name) || (rel == name && (is_dir || name == s))
        })
    }

    /// Select below the directory `dir`; `ignored` when a rule excludes `dir`.
    fn visit(
        &mut self,
        tracked: &Tracked<'_>,
        dir: &str,
        ignored: bool,
        out: &mut Vec<String>,
    ) -> Found {
        let mut found = Found::default();
        let entries = match fs::read_dir(self.work.join(dir)) {
            Ok(entries) => entries,
            Err(e) => {
                eprintln!("warning: could not open directory '{dir}/': {}", reason(&e));
                return found;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if name == ".git" {
                continue;
            }
            let name = name.to_string_lossy();
            let rel = if dir.is_empty() {
                name.into_owned()
            } else {
                format!("{dir}/{name}")
            };
            let ignored = ignored || self.rules.is_ignored(&rel, kind.is_dir());
            if kind.is_dir() {
                found.add(self.visit_directory(tracked, rel, ignored, out));
            } else if (kind.is_file() || kind.is_symlink())
                && !tracked.paths.contains(rel.as_str())
                && self.selects(&rel, false)
            {
                found.add(self.select(rel, ignored, out));
            }
        }
        found
    }

    fn visit_directory(
        &mut self,
        tracked: &Tracked<'_>,
        rel: String,
        ignored: bool,
        out: &mut Vec<String>,
    ) -> Found {
        if tracked.submodules.contains(rel.as_str()) {
            return Found::default();
        }
        if tracked.directories.contains(rel.as_str()) {
            return self.visit(tracked, &rel, ignored, out);
        }
        // A directory with a pathspec below it is not deleted itself, even when
        // `dir` names it too; only `dir/` counts for more.
        let named = format!("{rel}/");
        let leads = !self.specs.contains(&named)
            && self
                .specs
                .iter()
                .any(|s| is_below(s.trim_end_matches('/'), &rel));
        if !leads && !self.selects(&rel, true) {
            return Found::default();
        }
        let nested = holds_repository(&self.work.join(&rel));
        if nested && (!self.nested_repositories || leads) {
            return Found::default();
        }
        if leads {
            return self.visit(tracked, &rel, ignored, out);
        }
        // The answer is known without a look inside.
        if nested || ignored || !(self.directories || self.only_ignored) {
            return self.select(format!("{rel}/"), ignored, out);
        }
        let first = out.len();
        let below = self.visit(tracked, &rel, ignored, out);
        let whole = if self.only_ignored {
            below.ignored && !below.plain
        } else {
            !below.ignored
        };
        if whole {
            out.truncate(first);
            return self.select(format!("{rel}/"), self.only_ignored, out);
        }
        // An empty directory is an untracked path itself.
        Found {
            plain: below.plain || !below.ignored,
            ..below
        }
    }

    /// Record an untracked path when the options ask for its kind.
    fn select(&self, path: String, ignored: bool, out: &mut Vec<String>) -> Found {
        if ignored == self.only_ignored && (self.directories || !path.ends_with('/')) {
            out.push(path);
        }
        Found {
            ignored,
            plain: !ignored,
        }
    }
}

fn is_below(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// An I/O error as Git words it, without the `(os error N)` tail.
fn reason(e: &io::Error) -> String {
    let text = e.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_string()
}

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
        eprintln!(
            "warning: failed to remove {}: {}",
            quote_path(shown),
            reason(e)
        );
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
