//! The repository that the command works on, for code that is given a directory only.

use arks_repo::Repository;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

struct InUse {
    git_dir: PathBuf,
    work_tree: Option<PathBuf>,
    /// As it was given, when that is relative and leads there from the top of the work tree.
    given: Option<PathBuf>,
}

/// The first repository that this process opens for a command.
static IN_USE: OnceLock<InUse> = OnceLock::new();

/// `given` is the git directory as the command line or the environment names it.
pub(crate) fn remember(repo: &Repository, given: Option<PathBuf>) {
    IN_USE.get_or_init(|| {
        let at_top = |work: &Path| std::env::current_dir().is_ok_and(|cwd| same(&cwd, work));
        InUse {
            git_dir: repo.git_dir().to_path_buf(),
            work_tree: repo.work_tree().map(Path::to_path_buf),
            given: given.filter(|dir| dir.is_relative() && repo.work_tree().is_some_and(at_top)),
        }
    });
}

/// The git directory in use, when `work` is its work tree. It can be anywhere: git(1),
/// `--git-dir`, `GIT_DIR` and `core.worktree`.
pub(crate) fn git_dir_of(work: &Path) -> Option<&'static Path> {
    let used = IN_USE.get()?;
    let is_its = used.work_tree.as_deref().is_some_and(|w| same(w, work));
    is_its.then_some(used.git_dir.as_path())
}

/// How git names the directory `common` of the repository of `work`: `.git` where it is that,
/// else as it was given, or its whole path without `..`.
pub(crate) fn shown(work: &Path, common: &Path) -> String {
    let dot_git = work.join(".git");
    if dot_git.is_dir() && same(&dot_git, common) {
        return ".git".to_string();
    }
    let given = IN_USE.get().and_then(|used| used.given.clone());
    let dotted = common.components().any(|part| part == Component::ParentDir);
    let name = given
        .filter(|dir| same(&work.join(dir), common))
        .or_else(|| dotted.then(|| fs::canonicalize(common).ok())?)
        .unwrap_or_else(|| common.to_path_buf());
    let name = arks_repo::without_verbatim_prefix(name);
    let name = name.to_string_lossy();
    match cfg!(windows) {
        true => name.replace('\\', "/"),
        false => name.into_owned(),
    }
}

/// Whether both lead to one place.
fn same(a: &Path, b: &Path) -> bool {
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    a == b || real(a) == real(b)
}

/// Whether the directory `dot_git` is the git directory in use. A file that names it is not.
pub(crate) fn is_git_dir(dot_git: &Path) -> bool {
    IN_USE
        .get()
        .is_some_and(|used| dot_git.is_dir() && same(dot_git, &used.git_dir))
}

/// The directory below the top of `work` in which `.git` is the git directory in use.
pub(crate) fn directory_below(work: &Path) -> Option<PathBuf> {
    let git_dir = fs::canonicalize(git_dir_of(work)?).ok()?;
    let below = git_dir.strip_prefix(fs::canonicalize(work).ok()?).ok()?;
    let dir = below.parent().filter(|dir| *dir != Path::new(""))?;
    below.ends_with(".git").then(|| work.join(dir))
}
