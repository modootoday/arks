//! Where a hook runs and what its environment says about the repository.
//!
//! git(1) sets `GIT_DIR` and `GIT_WORK_TREE` for a hook only when the repository cannot be
//! found from its directory alone. A hook that goes into another repository works there.
//!
//! Cite: <https://git-scm.com/docs/githooks>.

use crate::cmd::hooks::hook_env_path;
use arks_repo::{GitDirKind, Repository};
use std::ffi::OsString;
use std::path::{Component, MAIN_SEPARATOR, Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// The hooks around a commit, which are told where its index is.
const WITH_INDEX: [&str; 5] = [
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
];

static INDEX: Mutex<Option<PathBuf>> = Mutex::new(None);

/// While this lives, hooks are told of another index than the usual one.
#[must_use = "the hooks get the usual index again when the guard is dropped"]
pub(super) struct IndexOfHooks(());

impl IndexOfHooks {
    pub(super) fn is(path: &Path) -> Self {
        *INDEX.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.to_path_buf());
        Self(())
    }
}

impl Drop for IndexOfHooks {
    fn drop(&mut self) {
        *INDEX.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub(crate) struct HookPlace {
    /// The top of the work tree, or where the command was called when there is none.
    dir: PathBuf,
    /// `GIT_DIR`; without it the hook finds `.git` in its directory.
    git_dir: Option<PathBuf>,
    /// `GIT_WORK_TREE`.
    work_tree: Option<PathBuf>,
    /// `GIT_PREFIX`: from `dir` to where the command was called.
    prefix: OsString,
    /// The repository is the one that the command was called in.
    own: bool,
    /// `GIT_DIR` and `GIT_WORK_TREE` that are not set here are taken away: they name another one.
    alone: bool,
}

fn real(path: &Path) -> PathBuf {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    arks_repo::without_verbatim_prefix(path)
}

/// `given`, as the caller in `from` wrote it, for a hook that starts at `top`. An
/// absolute name stays as it is, and another one gets the directory of the caller before it.
/// Only a name that leads from there straight into `top` is told from `top`, as measured with
/// git.
fn from_the_top(from: &Path, given: PathBuf, top: &Path) -> PathBuf {
    if given.is_absolute() {
        return given;
    }
    let whole = from.join(given);
    let texts = whole.to_str().zip(top.to_str());
    let below = texts.and_then(|(whole, top)| below(whole, top, MAIN_SEPARATOR));
    below.map(PathBuf::from).unwrap_or(whole)
}

/// What follows the directory `top` in `path`, both as written.
fn below<'a>(path: &'a str, top: &str, separator: char) -> Option<&'a str> {
    let slash = ['/', separator];
    let below = path.strip_prefix(top)?;
    let starts = below.starts_with(slash);
    starts.then(|| below.trim_start_matches(slash))
}

impl HookPlace {
    pub(crate) fn of(repo: &Repository) -> Self {
        let top = crate::util::work_tree(repo).ok();
        Self::in_the_own_repository(repo, top.as_deref()).unwrap_or_else(|| Self {
            dir: top.clone().unwrap_or_else(|| repo.git_dir().to_path_buf()),
            git_dir: Some(repo.git_dir().to_path_buf()),
            work_tree: top,
            prefix: OsString::new(),
            own: false,
            alone: false,
        })
    }

    /// The work tree `top` that the command has made. The hook finds the repository there.
    pub(crate) fn of_new_work_tree(top: &Path) -> Self {
        let called = crate::util::open_repo().map(|repo| Self::of(&repo));
        Self {
            dir: top.to_path_buf(),
            git_dir: None,
            work_tree: None,
            prefix: called.map(|place| place.prefix).unwrap_or_default(),
            own: false,
            alone: true,
        }
    }

    /// `None` when `repo` is another repository, such as the one of a submodule or a lane.
    fn in_the_own_repository(repo: &Repository, top: Option<&Path>) -> Option<Self> {
        let called_in = crate::util::cwd().ok()?;
        let git_dir = real(repo.git_dir());
        let used = crate::util::open_repo().ok()?;
        if real(used.git_dir()) != git_dir {
            return None;
        }
        let given = crate::util::effective_git_dir();
        let Some(top) = top else {
            let git_dir = given.unwrap_or_else(|| match real(&called_in) == git_dir {
                true => PathBuf::from("."),
                false => git_dir,
            });
            return Some(Self {
                dir: called_in,
                git_dir: Some(git_dir),
                work_tree: None,
                prefix: OsString::new(),
                own: true,
                alone: false,
            });
        };
        let (from, to) = (real(&called_in), real(top));
        let mut prefix = OsString::new();
        if let Ok(below) = from.strip_prefix(&to)
            && !below.as_os_str().is_empty()
        {
            prefix = below.as_os_str().to_os_string();
            prefix.push("/");
        }
        #[cfg(windows)]
        let prefix = OsString::from(prefix.to_string_lossy().replace('\\', "/"));
        let named = crate::util::effective_work_tree().is_some();
        let is_file = match &given {
            Some(dir) => called_in.join(dir).is_file(),
            None => used.kind() == GitDirKind::DotGitFile,
        };
        let says = |key| arks_config::ConfigSet::load(Some(repo.common_dir())).get(key);
        let git_dir = if is_file {
            Some(git_dir)
        } else if given.is_none() && !named && says("core.worktree").is_none() {
            None
        } else if from == to {
            Some(given.unwrap_or_else(|| PathBuf::from(".git")))
        } else if from.starts_with(&to) {
            Some(git_dir)
        } else if let Some(given) = given {
            Some(from_the_top(&from, given, &to))
        } else {
            let below = git_dir.strip_prefix(&to).map(Path::to_path_buf);
            Some(below.unwrap_or(git_dir))
        };
        Some(Self {
            dir: top.to_path_buf(),
            git_dir,
            work_tree: named.then(|| PathBuf::from(".")),
            prefix,
            own: true,
            alone: false,
        })
    }

    /// `path` as the hook is told of it: from the git directory, when it is in there.
    fn named(&self, repo: &Repository, path: &Path) -> PathBuf {
        let Ok(below) = path.strip_prefix(repo.git_dir()) else {
            return path.to_path_buf();
        };
        let git_dir = self.git_dir.as_deref().unwrap_or(Path::new(".git"));
        let git_dir = git_dir.components().filter(|c| *c != Component::CurDir);
        git_dir.collect::<PathBuf>().join(below)
    }

    /// [`Self::named`] for an argument or a message.
    pub(crate) fn shown(&self, repo: &Repository, path: &Path) -> String {
        let path = hook_env_path(&self.named(repo, path));
        path.to_string_lossy().into_owned()
    }

    /// Let the hook `name` start here, with the variables that git sets.
    pub(crate) fn apply(&self, hook: &mut Command, name: &str) {
        self.set(hook, WITH_INDEX.contains(&name));
    }

    /// The same for the editor of a commit message, which is told of the index too.
    pub(crate) fn apply_to_editor(&self, editor: &mut Command) {
        self.set(editor, true);
    }

    fn set(&self, hook: &mut Command, index: bool) {
        hook.current_dir(&self.dir).env("GIT_PREFIX", &self.prefix);
        if let Some(dir) = &self.git_dir {
            hook.env("GIT_DIR", hook_env_path(dir));
        }
        if let Some(dir) = &self.work_tree {
            hook.env("GIT_WORK_TREE", hook_env_path(dir));
        }
        if self.alone {
            hook.env_remove("GIT_DIR").env_remove("GIT_WORK_TREE");
        }
        if !self.own || !index {
            return;
        }
        let other = INDEX.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let given = std::env::var_os("GIT_INDEX_FILE").is_some_and(|name| !name.is_empty());
        if let Some(index) = other {
            hook.env("GIT_INDEX_FILE", hook_env_path(&index));
        } else if !given {
            // A file name in an argument is written shorter than this one.
            let index = match self.git_dir.as_deref().unwrap_or(Path::new(".git")) {
                dir if dir == Path::new(".") => PathBuf::from("index"),
                dir => dir.join("index"),
            };
            hook.env("GIT_INDEX_FILE", hook_env_path(&index));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::below;

    #[test]
    fn a_name_is_told_from_the_top_only_when_it_leads_straight_there() {
        for (path, top, separator, expected) in [
            ("/p/r/.git", "/p/r", '/', Some(".git")),
            ("/p/r//.git", "/p/r", '/', Some(".git")),
            ("/p/r/../r/.git", "/p/r", '/', Some("../r/.git")),
            ("/p/c/../r/.git", "/p/r", '/', None),
            ("/p/../p/r/.git", "/p/r", '/', None),
            ("/p/./r/.git", "/p/r", '/', None),
            ("/p/r2/.git", "/p/r", '/', None),
            // Only Windows takes a backslash for a separator.
            (r"/p/r\x/.git", "/p/r", '/', None),
            (r"C:\p\r\.git", r"C:\p\r", '\\', Some(".git")),
            (r"C:\p\r/.git", r"C:\p\r", '\\', Some(".git")),
            (r"C:\p\c\../r/.git", r"C:\p\r", '\\', None),
            ("C:/p/r/.git", r"C:\p\r", '\\', None),
        ] {
            assert_eq!(below(path, top, separator), expected, "{path} in {top}");
        }
    }
}
