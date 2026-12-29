//! What `clean` deletes: the removal, and the lines printed for it.
//!
//! [`Selection`] decides which paths go; [`Remover`] deletes exactly those. For a directory
//! that goes as a whole they are all that was in it when it was decided on, so a file that
//! comes later stays, and its directory with it. The one deletion of a whole tree is that of
//! a nested repository, which takes `-ff`.
//! Primary: git-clean(1), <https://git-scm.com/docs/git-clean>.

mod selected;

pub(crate) use selected::Selection;

use crate::cmd::diffcore::emit::quote_path;
use crate::cmd::ignore::Ignore;
use crate::cmd::mail::plain_io;
use crate::error::{CliError, CliResult};
use arks_index::IndexEntry;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// A path that was decided on.
pub(crate) struct Entry {
    path: PathBuf,
    kind: Kind,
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
        Self { path, kind }
    }

    /// Refuse an entry whose metadata cannot be read.
    pub(crate) fn examine(&self, work: &Path) -> CliResult<()> {
        fs::symlink_metadata(&self.path).map(|_| ()).map_err(|e| {
            CliError::fatal(format!(
                "Cannot lstat '{}': {}",
                self.name(work),
                plain_io(&e)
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

/// What the untracked path `path` is, with all that is in it. With `repositories` a nested
/// repository goes too.
fn everything(path: &Path, repositories: bool) -> Kind {
    if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
        return Kind::File;
    }
    let in_use = crate::repository_in_use::is_git_dir(&path.join(".git"));
    match repositories {
        true if holds_repository(path) => return Kind::Repository,
        false if in_use || holds_repository(path) => return Kind::Skipped,
        _ => {}
    }
    let mut entries = Vec::new();
    let mut kept = false;
    for entry in fs::read_dir(path).into_iter().flatten() {
        if let Ok(entry) = entry {
            let child = entry.path();
            let kind = everything(&child, repositories);
            entries.push(Entry::new(child, kind));
        } else {
            kept = true;
        }
    }
    Kind::Directory { entries, kept }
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

/// How much of `HEAD` counts: git 2.43.0 knows `ref:`, 246 blanks and `refs/` as a
/// branch, and with one blank more it does not.
const HEAD_BYTES: u64 = 255;
/// The longest `.git` file that git 2.43.0 follows; with one byte more it does not.
const GITFILE_BYTES: u64 = 1024 * 1024;

/// What `clean -d` takes, and with `all` what `clean -d -x` takes.
fn untracked(work: &Path, index: &[IndexEntry], all: bool) -> CliResult<Vec<Entry>> {
    let rules = match all {
        true => Ignore::explicit(work),
        false => Ignore::new(work),
    };
    let selection = Selection {
        work,
        rules,
        only_ignored: false,
        directories: true,
        nested_repositories: false,
        ignore_case: false,
        paths: None,
    };
    selection.entries(index)
}

/// Whether `clean -d`, or `clean -d -x` with `all`, skips the directory `dir` of `work`, which
/// has the git directory in use in it. Where something in `dir` is tracked or stays, it does not:
/// the other files go one by one.
pub(crate) fn skips(work: &Path, dir: &Path, index: &[IndexEntry], all: bool) -> bool {
    fn among(entries: &[Entry], dir: &Path) -> bool {
        entries.iter().any(|entry| match &entry.kind {
            Kind::Skipped => entry.path == dir,
            Kind::Directory { entries, .. } => among(entries, dir),
            Kind::File | Kind::Repository => false,
        })
    }
    untracked(work, index, all).is_ok_and(|entries| among(&entries, dir))
}

/// What `stash -u` and, with `all`, `stash -a` remove besides the files they have saved: an
/// untracked directory that is empty now, and in it a `.git` that is no repository. A file
/// that is found here has not been saved, so its directory stays.
pub(crate) fn remove_empty_directories(work: &Path, index: &[IndexEntry], all: bool) {
    let Ok(entries) = untracked(work, index, all) else {
        return;
    };
    let mut remover = Remover {
        dry_run: false,
        quiet: true,
        current_dir: std::env::current_dir().unwrap_or_default(),
        failed: false,
    };
    for entry in entries.iter().filter(|e| holds_no_file(e, work)) {
        remover.remove(entry, &entry.name(work));
    }
}

fn holds_no_file(entry: &Entry, work: &Path) -> bool {
    match &entry.kind {
        Kind::Directory { entries, .. } => entries.iter().all(|e| holds_no_file(e, work)),
        Kind::File => {
            let below = entry.path.strip_prefix(work).unwrap_or(&entry.path);
            below.components().any(|part| part.as_os_str() == ".git")
        }
        Kind::Repository | Kind::Skipped => false,
    }
}

/// Take the repositories below `work` out of `paths`, with every path in one, tracked or not.
pub(crate) fn leave_out_repositories(work: &Path, paths: &mut Vec<String>) {
    let mut known: HashMap<String, bool> = HashMap::new();
    paths.retain(|path| {
        !path.match_indices('/').any(|(end, _)| {
            let dir = &path[..end];
            if let Some(&repository) = known.get(dir) {
                return repository;
            }
            let repository = holds_repository(&work.join(dir));
            known.insert(dir.to_string(), repository);
            repository
        })
    });
}

/// Whether `dir` is the work tree of a repository of its own: its `.git` is one, or is a
/// file that says where one is (gitrepository-layout(5), "gitdir: <path>").
///
/// The repository in use is none of its own when its git directory is `.git` in `dir` and its
/// work tree begins above (`core.worktree`, `GIT_WORK_TREE`). With a `.git` file it is one, as
/// in git 2.43.0 and 2.56.1.
///
/// A `.git` file or a `commondir` that cannot be read or used counts as one, since
/// `clean` deletes the rest.
pub(crate) fn holds_repository(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    let Ok(meta) = fs::metadata(&dot_git) else {
        return false;
    };
    if !meta.is_file() {
        return meta.is_dir()
            && is_git_dir(&dot_git)
            && !crate::repository_in_use::is_git_dir(&dot_git);
    }
    if meta.len() > GITFILE_BYTES {
        return false;
    }
    let Ok(content) = fs::read(&dot_git) else {
        return true;
    };
    match content.strip_prefix(b"gitdir: ").map(named_path) {
        Some(Some(path)) if path.as_os_str().is_empty() => false,
        // A relative path starts at the directory `.git` is in.
        Some(Some(path)) => is_git_dir(&dir.join(path)),
        Some(None) => true,
        None => false,
    }
}

/// Whether `path` is laid out as a repository: a `HEAD` in it, and directories `objects`
/// and `refs` that can be entered, there or in the common directory. A common directory
/// that cannot be told counts as a repository, so that nothing in it is deleted.
/// Cite: <https://git-scm.com/docs/gitrepository-layout>, and
/// <https://git-scm.com/docs/git> for `GIT_COMMON_DIR` and `GIT_OBJECT_DIRECTORY`.
fn is_git_dir(path: &Path) -> bool {
    if !is_head(&path.join("HEAD")) {
        return false;
    }
    let named = |variable: &str| std::env::var_os(variable).map(PathBuf::from);
    let common = match named("GIT_COMMON_DIR").map_or_else(|| common_dir(path), CommonDir::At) {
        CommonDir::At(directory) => directory,
        CommonDir::Missing => return false,
        CommonDir::Unknown => return true,
    };
    let objects = named("GIT_OBJECT_DIRECTORY").unwrap_or_else(|| common.join("objects"));
    [objects, common.join("refs")]
        .iter()
        .all(|directory| can_enter(directory))
}

enum CommonDir {
    At(PathBuf),
    /// The file names something that is not there.
    Missing,
    /// The file is unusable. Git stops then, without deleting anything.
    Unknown,
}

/// The common directory of the repository at `git_dir`, itself without a `commondir`.
fn common_dir(git_dir: &Path) -> CommonDir {
    let file = git_dir.join("commondir");
    if fs::symlink_metadata(&file).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return CommonDir::At(git_dir.to_path_buf());
    }
    // A pipe is not opened: that would wait for a writer.
    let content = match fs::metadata(&file) {
        Ok(meta) if meta.is_file() => fs::read(&file).unwrap_or_default(),
        _ => Vec::new(),
    };
    if content.is_empty() {
        return CommonDir::Unknown;
    }
    let Some(named) = named_path(&content) else {
        return CommonDir::Unknown;
    };
    let dir = git_dir.join(&named);
    // A `/` or `/.` after the name of a file does not make it unusable.
    let Err(e) = fs::metadata(dir.components().collect::<PathBuf>()) else {
        return CommonDir::At(dir);
    };
    // Only a last name that is missing in a directory that exists is a plain "no".
    let named = named.to_string_lossy();
    let plain = !named.ends_with('/') && !named.ends_with("/.");
    if plain && e.kind() == io::ErrorKind::NotFound && dir.parent().is_some_and(Path::is_dir) {
        CommonDir::Missing
    } else {
        CommonDir::Unknown
    }
}

/// Whether `path` holds what a `HEAD` holds: `ref:` and a name below `refs/`, or the id of
/// a commit. A symbolic link counts by the name it has, not by what it leads to.
fn is_head(path: &Path) -> bool {
    if let Ok(target) = fs::read_link(path) {
        return target.as_os_str().as_encoded_bytes().starts_with(b"refs/");
    }
    if is_pipe(path) {
        // Reading would wait for ever; what cannot be told is kept.
        return true;
    }
    let mut start = Vec::new();
    let file = fs::File::open(path);
    if file
        .and_then(|f| f.take(HEAD_BYTES).read_to_end(&mut start))
        .is_err()
    {
        return false;
    }
    if let Some(name) = start.strip_prefix(b"ref:") {
        let blanks = name.iter().take_while(|b| b" \t\r\n".contains(b)).count();
        return name[blanks..].starts_with(b"refs/");
    }
    start.iter().take_while(|b| b.is_ascii_hexdigit()).count() >= 40
}

fn is_pipe(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        fs::metadata(path).is_ok_and(|meta| meta.file_type().is_fifo())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// The path in the content of a `.git` or `commondir` file: newlines at the end do not
/// belong to it, and it ends at a NUL. `None` when the system has no such path.
fn named_path(content: &[u8]) -> Option<PathBuf> {
    let end = content
        .iter()
        .rposition(|b| !b"\r\n".contains(b))
        .map_or(0, |last| last + 1);
    let path = content[..end].split(|&b| b == 0).next().unwrap_or_default();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(path)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(path).ok().map(PathBuf::from)
    }
}

/// Whether this user may look things up in the directory `path`. Git asks the same of a
/// file, so on Unix the system decides and the type does not matter.
fn can_enter(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `path` is a NUL-terminated string that outlives the call.
        unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        path.is_dir()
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
                plain_io(e)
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
            ignore_case: false,
            paths: None,
        }
        .entries(&[])
        .unwrap()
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

    /// Each line is a run of `git clean -fd` 2.43.0 with such a `.git`.
    #[test]
    fn a_directory_with_a_repository_is_told_from_others() {
        let id = "1".repeat(40);
        let blanks = |n: usize| format!("ref:{}refs/heads/main\n", " ".repeat(n));
        for (head, stays) in [
            ("ref: refs/heads/main\n", true),
            ("ref:\t\r\n refs/x", true),
            ("ref: refs\n", false),
            ("ref: heads/main\n", false),
            (" ref: refs/heads/main\n", false),
            ("", false),
            (&id, true),
            (&format!("{id}x\n"), true),
            (&id[1..], false),
            (&blanks(246), true),
            (&blanks(247), false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let git = tmp.path().join(".git");
            fs::create_dir_all(git.join("objects")).unwrap();
            fs::create_dir_all(git.join("refs")).unwrap();
            fs::write(git.join("HEAD"), head).unwrap();
            assert_eq!(holds_repository(tmp.path()), stays, "{head:?}");
            fs::remove_dir(git.join("refs")).unwrap();
            assert!(!holds_repository(tmp.path()), "{head:?} without refs");
        }
    }

    #[test]
    fn a_repository_is_found_through_gitdir_and_commondir() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir_all(real.join("objects")).unwrap();
        fs::create_dir_all(real.join("refs")).unwrap();
        fs::create_dir_all(real.join("linked")).unwrap();
        fs::write(real.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(real.join("linked/HEAD"), "ref: refs/heads/side\n").unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        for (file, stays) in [
            ("gitdir: ../real\n", true),
            ("gitdir: ../real\r\n\n", true),
            ("gitdir: ../real", true),
            ("gitdir:../real\n", false),
            ("gitdir: ../real \n", false),
            ("gitdir: ../real\nmore\n", false),
            ("gitdir: ../gone\n", false),
            ("gitdir: \n", false),
            ("gitdir: ../real/linked\n", false),
        ] {
            fs::write(dir.join(".git"), file).unwrap();
            assert_eq!(holds_repository(&dir), stays, "{file:?}");
        }
        for (commondir, stays) in [
            ("..\n", true),
            ("../\n", true),
            ("HEAD/\n", false),
            ("../..\n", false),
            ("gone\n", false),
            // Git stops here and deletes nothing.
            ("gone/x\n", true),
            ("gone/\n", true),
            ("", true),
        ] {
            fs::write(real.join("linked/commondir"), commondir).unwrap();
            assert_eq!(holds_repository(&dir), stays, "{commondir:?}");
        }
    }
}
