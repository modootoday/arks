//! What `clean` deletes: the decision about each path, the removal, and the
//! lines printed for both.
//!
//! [`Selection`] decides file by file and nested repository by nested
//! repository; [`Remover`] deletes exactly those and then the directories
//! that are empty. A directory in the list never stands for what is in it, so
//! a path that was not decided on stays, and its directory with it. The one
//! deletion of a whole tree is that of a nested repository, which takes `-ff`
//! and a pathspec that covers its root.
//! Primary: git-clean(1), <https://git-scm.com/docs/git-clean>.

use crate::cmd::diffcore::emit::quote_path;
use crate::cmd::ignore::Ignore;
use crate::error::{CliError, CliResult};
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

/// A path that was decided on.
pub(crate) struct Entry {
    path: PathBuf,
    kind: Kind,
    /// `false` when the path goes only together with the directory it is in.
    alone: bool,
}

enum Kind {
    /// Anything that is not a directory.
    File,
    /// Deleted when it is empty after its entries are gone.
    Directory {
        entries: Vec<Entry>,
        /// Something in it is not among the entries, so it stays.
        kept: bool,
    },
    /// A nested repository that is deleted with all that is in it.
    Repository,
    /// A nested repository that stays, which is reported.
    Skipped,
}

impl Entry {
    fn new(path: PathBuf, kind: Kind) -> Self {
        Self {
            path,
            kind,
            alone: true,
        }
    }

    fn with_directory(path: PathBuf, kind: Kind) -> Self {
        Self {
            path,
            kind,
            alone: false,
        }
    }

    /// The entries that go although the directory they are in stays.
    fn on_their_own(entries: Vec<Self>, out: &mut Vec<Self>) {
        for entry in entries {
            if entry.alone {
                out.push(entry);
            } else if let Kind::Directory { entries, .. } = entry.kind {
                Self::on_their_own(entries, out);
            }
        }
    }

    /// Refuse an entry whose metadata cannot be read.
    pub(crate) fn examine(&self, work: &Path) -> CliResult<()> {
        fs::symlink_metadata(&self.path).map(|_| ()).map_err(|e| {
            CliError::fatal(format!(
                "Cannot lstat '{}': {}",
                self.name(work),
                reason(&e)
            ))
        })
    }

    /// The path relative to `work`, with a `/` after a directory.
    pub(crate) fn name(&self, work: &Path) -> String {
        let rel = self.path.strip_prefix(work).unwrap_or(&self.path);
        let mut name = rel.to_string_lossy().into_owned();
        if cfg!(windows) {
            name = name.replace('\\', "/");
        }
        if !matches!(self.kind, Kind::File) {
            name.push('/');
        }
        name
    }
}

/// What is below a directory.
#[derive(Default)]
struct Found {
    /// There are ignored paths.
    ignored: bool,
    /// There are untracked paths that are not ignored.
    plain: bool,
    entries: Vec<Entry>,
    /// There are paths that are not among the entries.
    undecided: bool,
}

impl Found {
    fn kind(ignored: bool) -> Self {
        Self {
            ignored,
            plain: !ignored,
            ..Self::default()
        }
    }

    fn entry(self, entry: Entry) -> Self {
        Self {
            entries: vec![entry],
            ..self
        }
    }

    /// Take over what was found for one path of the directory.
    fn add(&mut self, other: Self) {
        self.ignored |= other.ignored;
        self.plain |= other.plain;
        self.undecided |= other.entries.is_empty();
        self.entries.extend(other.entries);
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
    /// The paths to delete, sorted by name.
    pub(crate) fn entries(&mut self, index: &[IndexEntry]) -> Vec<Entry> {
        let tracked = Tracked::new(index);
        let work = self.work;
        let found = self.visit(&tracked, work, "", false);
        let mut entries = Vec::new();
        Entry::on_their_own(found.entries, &mut entries);
        entries.sort_by_cached_key(|e| e.name(work));
        entries
    }

    /// Whether a pathspec names `rel` or a directory above it.
    fn selects(&self, rel: &str, is_dir: bool) -> bool {
        self.specs.iter().any(|s| {
            let name = s.trim_end_matches('/');
            s.is_empty() || is_below(rel, name) || (rel == name && (is_dir || name == s))
        })
    }

    /// Whether a pathspec points into the directory `rel`. The directory
    /// itself then stays, even when `dir` names it too; only `dir/` counts for
    /// more.
    fn leads_into(&self, rel: &str) -> bool {
        self.specs
            .iter()
            .any(|s| is_below(s.trim_end_matches('/'), rel))
            && !self.specs.contains(&format!("{rel}/"))
    }

    /// Decide about the paths in the directory `rel`; `ignored` when a rule
    /// excludes the directory.
    fn visit(&mut self, tracked: &Tracked<'_>, path: &Path, rel: &str, ignored: bool) -> Found {
        let mut found = Found::default();
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(e) => {
                eprintln!("warning: could not open directory '{rel}/': {}", reason(&e));
                return found;
            }
        };
        for entry in entries {
            let Ok((name, kind)) = entry.and_then(|e| Ok((e.file_name(), e.file_type()?))) else {
                found.undecided = true;
                continue;
            };
            if name == ".git" {
                continue;
            }
            let path = path.join(&name);
            let name = name.to_string_lossy();
            let rel = if rel.is_empty() {
                name.into_owned()
            } else {
                format!("{rel}/{name}")
            };
            let ignored = ignored || self.rules.is_ignored(&rel, kind.is_dir());
            found.add(if kind.is_dir() {
                self.visit_directory(tracked, path, &rel, ignored)
            } else if tracked.paths.contains(rel.as_str()) || !self.selects(&rel, false) {
                Found::default()
            } else if !kind.is_file() && !kind.is_symlink() {
                // Git does not list a socket or a pipe by itself.
                Found::default().entry(Entry::with_directory(path, Kind::File))
            } else if ignored == self.only_ignored {
                Found::kind(ignored).entry(Entry::new(path, Kind::File))
            } else {
                Found::kind(ignored)
            });
        }
        found
    }

    fn visit_directory(
        &mut self,
        tracked: &Tracked<'_>,
        path: PathBuf,
        rel: &str,
        ignored: bool,
    ) -> Found {
        if tracked.submodules.contains(rel) {
            return Found::default();
        }
        if tracked.directories.contains(rel) {
            return self.visit(tracked, &path, rel, ignored);
        }
        let selected = self.selects(rel, true);
        let leads = self.leads_into(rel);
        if !leads && !selected {
            return Found::default();
        }
        if holds_repository(&path) {
            return self.nested_repository(path, ignored, selected, leads);
        }
        if ignored && !self.only_ignored {
            return Found::kind(true);
        }
        if !leads && !self.directories && (ignored || !self.only_ignored) {
            return Found::kind(ignored);
        }
        let below = self.visit(tracked, &path, rel, ignored);
        // Not yet as Git: with `-X`, Git deletes an ignored directory as a whole
        // even when the pathspec names only something in it.
        let whole = !leads
            && if self.only_ignored {
                ignored || (below.ignored && !below.plain)
            } else {
                !below.ignored
            };
        // An empty directory is an untracked path itself.
        let found = Found {
            ignored: ignored || below.ignored,
            plain: !ignored && (below.plain || !below.ignored),
            ..Found::default()
        };
        // A directory in the place of a tracked file belongs to that change.
        if whole && (!self.directories || tracked.paths.contains(rel)) {
            return found;
        }
        let Found {
            mut entries,
            undecided: kept,
            ..
        } = below;
        // Not a repository, or the directory would not have come this far.
        let dot_git = path.join(".git");
        if fs::symlink_metadata(&dot_git).is_ok() {
            let kind = self.everything(&dot_git);
            entries.push(Entry::with_directory(dot_git, kind));
        }
        found.entry(Entry {
            path,
            kind: Kind::Directory { entries, kept },
            alone: whole,
        })
    }

    fn nested_repository(
        &self,
        path: PathBuf,
        ignored: bool,
        selected: bool,
        leads: bool,
    ) -> Found {
        if !self.nested_repositories {
            Found::default().entry(Entry::with_directory(path, Kind::Skipped))
        } else if ignored != self.only_ignored {
            Found::kind(ignored)
        } else if leads && selected {
            Found::default().entry(Entry::with_directory(path, Kind::Repository))
        } else if leads {
            Found::default()
        } else if self.directories {
            Found::kind(ignored).entry(Entry::new(path, Kind::Repository))
        } else {
            Found::kind(ignored)
        }
    }

    /// All that is in a `.git` that is no repository.
    fn everything(&self, path: &Path) -> Kind {
        if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
            return Kind::File;
        }
        if holds_repository(path) {
            return if self.nested_repositories {
                Kind::Repository
            } else {
                Kind::Skipped
            };
        }
        let mut entries = Vec::new();
        let mut kept = false;
        for entry in fs::read_dir(path).into_iter().flatten() {
            if let Ok(entry) = entry {
                let child = entry.path();
                let kind = self.everything(&child);
                entries.push(Entry::with_directory(child, kind));
            } else {
                kept = true;
            }
        }
        Kind::Directory { entries, kept }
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

/// An `-e` pattern as a line of an ignore file: there a leading `#` and
/// trailing blanks need a backslash, on the command line they count as given.
pub(crate) fn exclude_line(pattern: &str) -> String {
    let start = pattern.trim_end_matches(' ');
    let mut blanks = pattern.len() - start.len();
    let mut line = String::new();
    if pattern.starts_with('#') {
        line.push('\\');
    }
    line.push_str(start);
    if blanks > 0 && start.ends_with('\\') {
        line.push(' ');
        blanks -= 1;
    }
    line.push_str(&"\\ ".repeat(blanks));
    line
}

/// Whether `dir` is the work tree of a repository of its own, by the rule of
/// Git (`is_nonbare_repository_dir`, setup.c): its `.git` is a git directory
/// or a file that names one (linked worktree, submodule checkout).
fn holds_repository(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    let Ok(meta) = fs::metadata(&dot_git) else {
        return false;
    };
    if meta.is_dir() {
        return is_git_dir(&dot_git);
    }
    // Git reads no `.git` file above this size.
    if !meta.is_file() || meta.len() > 1 << 20 {
        return false;
    }
    let Ok(text) = fs::read(&dot_git) else {
        // Git keeps the directory when it cannot read the file.
        return true;
    };
    let Some(name) = text.strip_prefix(b"gitdir: ") else {
        return false;
    };
    let end = name
        .iter()
        .rposition(|b| !matches!(b, b'\n' | b'\r'))
        .map_or(0, |i| i + 1);
    end > 0 && is_git_dir(&dir.join(String::from_utf8_lossy(&name[..end]).as_ref()))
}

/// Whether `path` is a git directory: a valid `HEAD`, and `objects` and `refs`
/// that can be entered.
fn is_git_dir(path: &Path) -> bool {
    let common = arks_repo::resolve_common_dir(path).unwrap_or_else(|_| path.to_path_buf());
    let can_enter = |name: &str| fs::metadata(common.join(name).join(".")).is_ok();
    is_head(&path.join("HEAD")) && can_enter("objects") && can_enter("refs")
}

/// Whether `path` is a valid `HEAD`: a symbolic link into `refs/`, a file with
/// `ref: refs/...`, or one with an object id.
fn is_head(path: &Path) -> bool {
    if let Ok(target) = fs::read_link(path) {
        return target.to_string_lossy().starts_with("refs/");
    }
    let Ok(text) = fs::read(path) else {
        return false;
    };
    match text.strip_prefix(b"ref:") {
        Some(name) => name.trim_ascii_start().starts_with(b"refs/"),
        None => text.len() >= 40 && text[..40].iter().all(u8::is_ascii_hexdigit),
    }
}

/// Deletes the entries `clean` has selected, or names them with `-n`.
pub(crate) struct Remover {
    pub(crate) dry_run: bool,
    pub(crate) quiet: bool,
    /// The directory the command runs in, which is never deleted.
    pub(crate) current_dir: PathBuf,
    /// A path could not be deleted; `clean` then exits 1.
    pub(crate) failed: bool,
}

impl Remover {
    /// Delete `entry`, printed as `shown`.
    pub(crate) fn remove(&mut self, entry: &Entry, shown: &str) {
        if fs::symlink_metadata(&entry.path).is_ok() && self.delete(entry, shown) {
            self.report(shown);
        }
    }

    /// `false` when the entry, or something in it, stays.
    fn delete(&mut self, entry: &Entry, shown: &str) -> bool {
        let path = &entry.path;
        match &entry.kind {
            Kind::File => self.attempt(shown, || fs::remove_file(path)),
            Kind::Skipped => self.skip(shown),
            Kind::Repository if self.current_dir.starts_with(path) => self.refuse(),
            Kind::Repository => self.attempt(shown, || fs::remove_dir_all(path)),
            Kind::Directory { entries, kept } => self.delete_directory(path, entries, *kept, shown),
        }
    }

    /// Delete the entries of a directory, then the directory if it is empty.
    /// Entries that go while the directory stays are reported one by one.
    fn delete_directory(&mut self, dir: &Path, entries: &[Entry], kept: bool, shown: &str) -> bool {
        let dot_git = dir.join(".git");
        let unnamed =
            fs::symlink_metadata(&dot_git).is_ok() && !entries.iter().any(|e| e.path == dot_git);
        if unnamed || holds_repository(dir) {
            // It became a repository after the decision.
            return self.skip(shown);
        }
        let mut removed = Vec::new();
        for entry in entries {
            let name = entry.path.file_name().unwrap_or_default();
            let child = format!("{}/{}", shown.trim_end_matches('/'), name.to_string_lossy());
            if self.delete(entry, &child) {
                removed.push(child);
            }
        }
        let gone = !kept
            && removed.len() == entries.len()
            && if dir == self.current_dir {
                self.refuse()
            } else {
                self.attempt(shown, || fs::remove_dir(dir))
            };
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
        let result = delete();
        if let Err(e) = &result {
            self.failed = true;
            eprintln!(
                "warning: failed to remove {}: {}",
                quote_path(shown),
                reason(e)
            );
        }
        result.is_ok()
    }

    fn skip(&self, shown: &str) -> bool {
        self.print("Would skip repository", "Skipping repository", shown);
        false
    }

    fn report(&self, shown: &str) {
        self.print("Would remove", "Removing", shown);
    }

    fn print(&self, would: &str, does: &str, shown: &str) {
        if !self.quiet {
            let verb = if self.dry_run { would } else { does };
            println!("{verb} {}", quote_path(shown));
        }
    }

    fn refuse(&self) -> bool {
        let verb = if self.dry_run {
            "Would refuse"
        } else {
            "Refusing"
        };
        println!("{verb} to remove current working directory");
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }

    fn selected(work: &Path) -> Vec<Entry> {
        Selection {
            work,
            rules: Ignore::explicit(work),
            only_ignored: false,
            directories: true,
            nested_repositories: true,
            specs: vec![String::new()],
        }
        .entries(&[])
    }

    fn remove(entries: &[Entry], work: &Path) -> bool {
        let mut remover = Remover {
            dry_run: false,
            quiet: true,
            current_dir: work.to_path_buf(),
            failed: false,
        };
        for entry in entries {
            remover.remove(entry, &entry.name(work));
        }
        remover.failed
    }

    #[test]
    fn a_path_that_was_not_decided_on_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path();
        write(work, "new/a");
        write(work, "new/sub/b");
        write(work, "other/c");
        let entries = selected(work);
        write(work, "new/sub/late");
        assert!(remove(&entries, work));
        assert!(work.join("new/sub/late").exists());
        assert!(!work.join("new/sub/b").exists());
        assert!(!work.join("new/a").exists());
        assert!(!work.join("other").exists());
    }

    #[test]
    fn a_repository_that_was_not_decided_on_stops_only_its_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path();
        write(work, "new/a");
        write(work, "new/sub/b");
        let entries = selected(work);
        write(work, "new/sub/.git/HEAD");
        remove(&entries, work);
        assert!(work.join("new/sub/b").exists());
        assert!(work.join("new/sub/.git/HEAD").exists());
        assert!(!work.join("new/a").exists());
    }
}
