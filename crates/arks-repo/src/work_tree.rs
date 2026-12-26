//! Which directory is the work tree, after git(1), OPTIONS, and git-config(1),
//! core.bare and core.worktree. "Measured" marks what runs of git 2.43.0 and
//! 2.56.1 add; where the two differ, 2.56.1 counts.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf, Prefix};
use std::{fs, io};

use crate::config_text::{Entries, Entry, config_bool};

/// The number in git's message. Measured: 33 links in one path are still
/// followed, the next one is refused.
const LINKS_NAMED: usize = 32;

/// How the git directory was reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitDirReached {
    /// Named by `GIT_DIR` or `--git-dir`.
    Explicit,
    /// Found as `<dir>/.git`, a directory or a file.
    DiscoveredIn(PathBuf),
    /// The search found a directory that is itself a git directory.
    DiscoveredGitDir,
}

/// `core.bare` and `core.worktree`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CoreLayout {
    pub bare: Option<bool>,
    /// On Unix the bytes of the value, unchanged.
    pub worktree: Option<PathBuf>,
}

/// What the command line and the environment say.
#[derive(Debug, Clone)]
pub struct WorkTreeRequest {
    /// `--work-tree` or `GIT_WORK_TREE`, absolute.
    pub work_tree: Option<PathBuf>,
    /// `GIT_IMPLICIT_WORK_TREE`, or the text of its error.
    pub implicit_work_tree: Result<bool, String>,
    /// `--bare`.
    pub bare_option: bool,
    /// Where the command was started.
    pub cwd: PathBuf,
}

impl WorkTreeRequest {
    /// Nothing from the command line or the environment.
    pub fn discovery_only(cwd: PathBuf) -> Self {
        Self {
            work_tree: None,
            implicit_work_tree: Ok(true),
            bare_option: false,
            cwd,
        }
    }
}

/// The answer of [`resolve_work_tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkTree {
    pub work_tree: Option<PathBuf>,
    /// `core.bare` after `--bare` has had its say.
    pub core_bare: Option<bool>,
    /// git warns: core.bare and core.worktree do not make sense.
    pub bare_and_worktree_conflict: bool,
}

/// Puts the two keys of `file`, whose bytes are `text`, over those in `core`.
/// Measured: the first bad key or bad line in the order of the file is
/// reported. Prints the `error:` line that git has before its last message.
pub(crate) fn read_core_layout(
    text: &[u8],
    file: &Path,
    core: &mut CoreLayout,
) -> Result<(), String> {
    let bad_line = |line| {
        message(&format!(
            "bad config line {line} in file {}",
            file.display()
        ))
    };
    for entry in Entries::new(text) {
        let entry = entry.map_err(bad_line)?;
        if entry.section != "core" || entry.subsection.is_some() {
            continue;
        }
        match entry.key.as_str() {
            "bare" => core.bare = Some(bare_value(&entry)?),
            "worktree" => {
                let Some(value) = &entry.value else {
                    eprintln!("error: missing value for 'core.worktree'");
                    return Err(bad_line(entry.line));
                };
                core.worktree = Some(path_from_bytes(value));
            }
            _ => {}
        }
    }
    Ok(())
}

fn bare_value(entry: &Entry) -> Result<bool, String> {
    let value = entry.value.as_deref();
    config_bool(value).ok_or_else(|| {
        let value = String::from_utf8_lossy(value.unwrap_or_default());
        message(&format!(
            "bad boolean config value '{value}' for 'core.bare'"
        ))
    })
}

/// The work tree that git uses, or git's message.
/// Measured order: the request, `--bare`, `core.worktree` (unless `core.bare`
/// is true), `core.bare`, and then how the git directory was reached.
pub fn resolve_work_tree(
    git_dir: &Path,
    reached: &GitDirReached,
    core: &CoreLayout,
    request: &WorkTreeRequest,
) -> Result<ResolvedWorkTree, String> {
    let is_core_bare = core.bare == Some(true);
    let mut conflict = false;
    let work_tree = if let Some(path) = &request.work_tree {
        Some(real_path(path)?)
    } else if request.bare_option {
        // 2.43.0 still looks at core.worktree here.
        None
    } else if let Some(path) = &core.worktree {
        conflict = is_core_bare;
        if conflict {
            None
        } else {
            Some(configured_work_tree(&request.cwd.join(git_dir), path)?)
        }
    } else if is_core_bare {
        None
    } else {
        match reached {
            GitDirReached::DiscoveredGitDir => None,
            GitDirReached::DiscoveredIn(dir) => Some(physical(dir)),
            // git-config(1), core.worktree: the current directory. Measured:
            // GIT_IMPLICIT_WORK_TREE is read here and nowhere else.
            GitDirReached::Explicit => request
                .implicit_work_tree
                .clone()?
                .then(|| physical(&request.cwd)),
        }
    };
    Ok(ResolvedWorkTree {
        work_tree,
        // Measured: --bare does not override `core.bare = false`.
        core_bare: core.bare.or(request.bare_option.then_some(true)),
        bare_and_worktree_conflict: conflict,
    })
}

/// The answer of `rev-parse --is-bare-repository`.
///
/// Measured: true without a work tree, unless `core.bare` is false.
pub fn is_bare(core_bare: Option<bool>, work_tree: Option<&Path>) -> bool {
    work_tree.is_none() && core_bare != Some(false)
}

/// A path without the Windows `\\?\` form, any other path unchanged.
pub fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return path;
    };
    let mut short = OsString::new();
    match prefix.kind() {
        Prefix::VerbatimDisk(letter) => short.push(format!("{}:", char::from(letter))),
        Prefix::VerbatimUNC(server, share) => {
            short.push(r"\\");
            short.push(server);
            short.push(r"\");
            short.push(share);
        }
        _ => return path,
    }
    short.push(parts.as_path());
    PathBuf::from(short)
}

/// The directory that `core.worktree` names.
/// git-config(1), core.worktree: absolute, or relative to the git directory.
/// Measured: an absolute one may lack its last part, a relative one is entered.
fn configured_work_tree(git_dir: &Path, value: &Path) -> Result<PathBuf, String> {
    if value.has_root() {
        return real_path(&git_dir.join(value));
    }
    enter(git_dir, value).map_err(|error| {
        let (value, reason) = (value.display(), reason(&error));
        message(&format!("cannot chdir to '{value}': {reason}"))
    })
}

/// The directory where a change to `value` from `base` ends.
fn enter(base: &Path, value: &Path) -> io::Result<PathBuf> {
    if value.as_os_str().is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let target = without_verbatim_prefix(base.to_path_buf()).join(value);
    // With `.` at the end the system also asks for the right to enter.
    if !fs::metadata(target.join("."))?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    fs::canonicalize(target).map(without_verbatim_prefix)
}

/// A directory without links; as it is if the system cannot tell.
fn physical(dir: &Path) -> PathBuf {
    without_verbatim_prefix(fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()))
}

/// Follows all links of an absolute path. Only the last part may be missing,
/// and only if nothing comes after it, not even a separator (measured).
fn real_path(path: &Path) -> Result<PathBuf, String> {
    let mut found = PathBuf::new();
    let mut waiting = steps(path);
    let mut goes_on = has_open_end(path);
    let mut links = 0;
    while let Some(step) = waiting.pop() {
        match Path::new(&step).components().next() {
            Some(Component::Prefix(_) | Component::RootDir) => found.push(&step),
            Some(Component::ParentDir) => {
                found.pop();
            }
            Some(Component::Normal(name)) => {
                found.push(name);
                let may_lack = waiting.is_empty() && !goes_on;
                let Some(target) = link_target(&found, may_lack)? else {
                    continue;
                };
                links += 1;
                if links > LINKS_NAMED + 1 {
                    let path = path.display();
                    let text = format!("More than {LINKS_NAMED} nested symlinks on path '{path}'");
                    return Err(message(&text));
                }
                goes_on |= waiting.is_empty() && has_open_end(&target);
                found.pop();
                waiting.extend(steps(&target));
            }
            Some(Component::CurDir) | None => {}
        }
    }
    // Windows: the names as the disk has them, long and in their own case.
    Ok(if cfg!(windows) {
        physical(&found)
    } else {
        found
    })
}

/// Where the link `path` leads, `None` for anything else.
fn link_target(path: &Path, may_lack: bool) -> Result<Option<PathBuf>, String> {
    let target = match fs::symlink_metadata(path) {
        Ok(data) if data.file_type().is_symlink() => fs::read_link(path).map(Some),
        Ok(_) => Ok(None),
        Err(error) if may_lack && error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    target.map_err(|error| {
        let (path, reason) = (path.display(), reason(&error));
        message(&format!("Invalid path '{path}': {reason}"))
    })
}

/// The parts of a path, the first one last.
fn steps(path: &Path) -> Vec<OsString> {
    let parts = path.components().rev();
    parts.map(|part| part.as_os_str().to_os_string()).collect()
}

/// Tells whether a path ends in a separator or in `.` after one.
/// [`Path::components`] leaves both out.
fn has_open_end(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    let bytes = bytes.strip_suffix(b".").unwrap_or(bytes);
    let last = bytes.last().map(|&b| char::from(b));
    last.is_some_and(std::path::is_separator)
}

/// The words git has for an error, the same on every system.
fn reason(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "No such file or directory".into(),
        io::ErrorKind::NotADirectory => "Not a directory".into(),
        io::ErrorKind::PermissionDenied => "Permission denied".into(),
        _ => {
            // Unix: the words of the system are the ones git prints.
            let text = error.to_string();
            let end = text.rfind(" (os error").unwrap_or(text.len());
            text[..end].to_string()
        }
    }
}

/// Measured: git prints `?` for control bytes other than tab and line end.
fn message(text: &str) -> String {
    let shown = |c: char| {
        if c.is_ascii_control() && !matches!(c, '\t' | '\n') {
            '?'
        } else {
            c
        }
    };
    text.chars().map(shown).collect()
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(bytes).into()
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    String::from_utf8_lossy(bytes).into_owned().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A new directory that holds `repo.git`, `wt` and `cwd`.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("arks-work-tree-{}-{count}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            for name in ["repo.git", "wt", "cwd"] {
                fs::create_dir_all(dir.join(name)).unwrap();
            }
            fs::write(dir.join("repo.git").join("HEAD"), "x").unwrap();
            Self(physical(&dir))
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        fn request(&self) -> WorkTreeRequest {
            WorkTreeRequest::discovery_only(self.path("cwd"))
        }

        fn resolve(
            &self,
            reached: &GitDirReached,
            core: &CoreLayout,
            request: &WorkTreeRequest,
        ) -> Result<ResolvedWorkTree, String> {
            resolve_work_tree(&self.path("repo.git"), reached, core, request)
        }

        /// The answer for a named git directory with this `core.worktree`.
        fn configured(&self, value: impl Into<PathBuf>) -> Result<Option<PathBuf>, String> {
            let core = layout(None, Some(value.into()));
            let answer = self.resolve(&GitDirReached::Explicit, &core, &self.request())?;
            Ok(answer.work_tree)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn layout(bare: Option<bool>, worktree: Option<PathBuf>) -> CoreLayout {
        CoreLayout { bare, worktree }
    }

    #[test]
    fn keys_of_the_layout() {
        let file = Path::new("config");
        let mut core = CoreLayout::default();
        let text = b"[core]\nbare\nworktree = a\n[core \"x\"]\nbare = 0\n";
        read_core_layout(text, file, &mut core).unwrap();
        assert_eq!(core, layout(Some(true), Some("a".into())));
        read_core_layout(b"[core]\nbare = no\n", file, &mut core).unwrap();
        assert_eq!(core, layout(Some(false), Some("a".into())));
    }

    #[test]
    fn first_error_of_the_layout() {
        let bad = "bad boolean config value 'a?b' for 'core.bare'";
        for (text, want) in [
            ("[core]\nbare = a\rb\n%\n", bad),
            ("[core]\n%\nbare = x\n", "bad config line 2 in file config"),
            ("[core]\nworktree\n", "bad config line 2 in file config"),
        ] {
            let mut core = CoreLayout::default();
            let answer = read_core_layout(text.as_bytes(), Path::new("config"), &mut core);
            assert_eq!(answer, Err(want.to_string()), "{text:?}");
        }
    }

    #[test]
    fn work_tree_without_configuration() {
        let dir = Scratch::new();
        let core = CoreLayout::default();
        let tree = |reached: GitDirReached, request: &WorkTreeRequest| {
            dir.resolve(&reached, &core, request).unwrap().work_tree
        };
        let mut request = dir.request();
        let found = GitDirReached::DiscoveredIn(dir.path("wt"));
        assert_eq!(
            tree(GitDirReached::Explicit, &request),
            Some(dir.path("cwd"))
        );
        assert_eq!(tree(GitDirReached::DiscoveredGitDir, &request), None);
        request.implicit_work_tree = Err("bad".into());
        assert_eq!(tree(found.clone(), &request), Some(dir.path("wt")));
        let answer = dir.resolve(&GitDirReached::Explicit, &core, &request);
        assert_eq!(answer, Err("bad".into()));
        request.implicit_work_tree = Ok(false);
        assert_eq!(tree(GitDirReached::Explicit, &request), None);
        request.work_tree = Some(dir.path("new"));
        assert_eq!(tree(found, &request), Some(dir.path("new")));
    }

    #[test]
    fn bare_and_configured_work_tree() {
        let dir = Scratch::new();
        let mut request = dir.request();
        let named = GitDirReached::Explicit;
        let both = layout(Some(true), Some(dir.path("wt")));
        let answer = dir.resolve(&named, &both, &request).unwrap();
        assert!(answer.bare_and_worktree_conflict && answer.work_tree.is_none());

        request.bare_option = true;
        let answer = dir.resolve(&named, &both, &request).unwrap();
        assert!(!answer.bare_and_worktree_conflict && answer.work_tree.is_none());
        for (bare, want) in [(None, true), (Some(false), false)] {
            let answer = dir.resolve(&named, &layout(bare, None), &request).unwrap();
            assert_eq!((answer.core_bare, answer.work_tree), (Some(want), None));
        }

        request.work_tree = Some(dir.path("cwd"));
        let answer = dir.resolve(&named, &both, &request).unwrap();
        assert_eq!(answer.work_tree, Some(dir.path("cwd")));
        assert!(!answer.bare_and_worktree_conflict);
    }

    #[test]
    fn answers_for_bare() {
        let tree = Some(Path::new("x"));
        assert!(is_bare(None, None) && is_bare(Some(true), None));
        assert!(!is_bare(Some(false), None) && !is_bare(Some(true), tree));
    }

    #[test]
    fn relative_core_worktree() {
        let dir = Scratch::new();
        let up = Path::new("..");
        assert_eq!(dir.configured(up.join("wt")), Ok(Some(dir.path("wt"))));
        assert_eq!(dir.configured("."), Ok(Some(dir.path("repo.git"))));
        for (value, reason) in [
            ("", "No such file or directory"),
            ("none", "No such file or directory"),
            ("HEAD", "Not a directory"),
        ] {
            let want = format!("cannot chdir to '{value}': {reason}");
            assert_eq!(dir.configured(value), Err(want));
        }
    }

    #[test]
    fn absolute_core_worktree() {
        let dir = Scratch::new();
        let up = dir.path("wt").join("..").join("new");
        assert_eq!(dir.configured(up), Ok(Some(dir.path("new"))));
        let lacks = dir.path("no");
        let want = format!(
            "Invalid path '{}': No such file or directory",
            lacks.display()
        );
        for value in [
            lacks.join("x"),
            lacks.join(""),
            lacks.join(".."),
            lacks.join("."),
        ] {
            assert_eq!(dir.configured(value), Err(want.clone()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_in_core_worktree() {
        use std::os::unix::fs::symlink;
        let dir = Scratch::new();
        symlink("wt", dir.path("link")).unwrap();
        symlink("new", dir.path("near")).unwrap();
        symlink("loop", dir.path("loop")).unwrap();
        symlink("wt", dir.path("0")).unwrap();
        for i in 1..=33 {
            symlink((i - 1).to_string(), dir.path(&i.to_string())).unwrap();
        }
        assert_eq!(dir.configured(dir.path("32")), Ok(Some(dir.path("wt"))));
        assert!(dir.configured(dir.path("33")).is_err());
        assert_eq!(dir.configured("../link"), Ok(Some(dir.path("wt"))));
        assert_eq!(
            dir.configured(dir.path("link/x")),
            Ok(Some(dir.path("wt/x")))
        );
        assert_eq!(dir.configured(dir.path("near")), Ok(Some(dir.path("new"))));
        assert!(dir.configured(dir.path("near/")).is_err());
        let answer = dir.configured(dir.path("loop"));
        assert!(answer.is_err_and(|text| text.starts_with("More than 32 nested symlinks")));
    }

    #[test]
    fn verbatim_prefix() {
        let short = |text: &str| without_verbatim_prefix(text.into());
        assert_eq!(short("x"), Path::new("x"));
        if cfg!(windows) {
            assert_eq!(short(r"\\?\C:\x"), Path::new(r"C:\x"));
            assert_eq!(short(r"\\?\UNC\s\x"), Path::new(r"\\s\x"));
            assert_eq!(short(r"\\?\UNC\s\x\y"), Path::new(r"\\s\x\y"));
        } else {
            assert_eq!(short(r"\\?\C:\x"), Path::new(r"\\?\C:\x"));
        }
    }
}
