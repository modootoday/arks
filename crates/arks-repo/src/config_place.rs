//! How messages name the configuration files of the repository a command works on.
//! Measured with git 2.43.0 and 2.56.1: `.git/config` below the top of a work tree, `./config`
//! in a git directory, `<dir>/config` for a named directory `<dir>`, and the whole path where
//! a file leads to the directory (`.git` of a linked work tree or submodule, `commondir`).

use std::env;
use std::path::{Path, PathBuf};

use arks_config::ConfigPlace;

use crate::discover::{
    Discovery, GitDirKind, discover, looks_like_git_dir, read_git_file, resolve_common_dir,
};

/// The configuration of the repository that `git_dir` names (`--git-dir` or `GIT_DIR`, as given
/// and as [`resolved_path`](crate::resolved_path)), or that is found from `cwd`. `None` when
/// there is none, or when it cannot be opened.
pub fn config_place(git_dir: Option<(&Path, &Path)>, cwd: &Path) -> Option<ConfigPlace> {
    let Some((typed, git_dir)) = git_dir else {
        return of_found(&discover(cwd).ok()?, cwd);
    };
    let followed = git_dir.is_file();
    let git_dir = match followed {
        true => read_git_file(git_dir).ok()?,
        false => git_dir.to_path_buf(),
    };
    looks_like_git_dir(&git_dir)
        .then(|| of_named(typed, &git_dir, followed))
        .flatten()
}

/// For a repository found from `start`. Only from the current directory the names are short.
pub(crate) fn of_found(found: &Discovery, start: &Path) -> Option<ConfigPlace> {
    let here = env::current_dir().is_ok_and(|dir| dir == start);
    let shown = match found.kind {
        GitDirKind::Bare if here => {
            return Some(ConfigPlace::inside(&found.git_dir, found.git_dir == start));
        }
        GitDirKind::DotGitDir if here => ".git",
        _ => return Some(ConfigPlace::whole(&found.git_dir)),
    };
    named(&found.git_dir, shown)
}

/// For the directory `git_dir` that was given as `typed`, or that the file `typed` leads to.
pub(crate) fn of_named(typed: &Path, git_dir: &Path, followed: bool) -> Option<ConfigPlace> {
    match followed {
        false => named(git_dir, &typed.to_string_lossy()),
        true => Some(ConfigPlace::whole(git_dir)),
    }
}

fn named(git_dir: &Path, shown: &str) -> Option<ConfigPlace> {
    let common_dir = resolve_common_dir(git_dir).ok()?;
    let common_shown = match env::var_os("GIT_COMMON_DIR").filter(|v| !v.is_empty()) {
        Some(typed) => typed.to_string_lossy().into_owned(),
        None if common_dir == git_dir => shown.to_string(),
        None => whole(&common_dir),
    };
    Some(ConfigPlace::named(
        git_dir,
        shown,
        &common_dir,
        &common_shown,
    ))
}

fn whole(dir: &Path) -> String {
    let dir: PathBuf = crate::work_tree::without_verbatim_prefix(dir.to_path_buf());
    dir.to_string_lossy().into_owned()
}
