//! Where a command was started, seen from the repository: what `rev-parse` prints of it.
//!
//! Cite: https://git-scm.com/docs/git-rev-parse

use crate::error::{CliError, CliResult};
use arks_repo::Repository;
use std::path::{Path, PathBuf};

pub(super) struct Place {
    pub(super) cwd: PathBuf,
    /// The work tree that `open_repo` resolved.
    pub(super) work: Option<PathBuf>,
    /// The current directory is in the work tree, and not in the git directory.
    pub(super) in_work_tree: bool,
    /// The current directory below the work tree.
    pub(super) prefix: PathBuf,
}

pub(super) fn canon(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

impl Place {
    pub(super) fn of(repo: &Repository) -> CliResult<Self> {
        let cwd = canon(&crate::util::cwd()?);
        let work = repo.work_tree().map(canon);
        let below = work.as_ref().and_then(|w| cwd.strip_prefix(w).ok());
        let prefix = below.filter(|_| !cwd.starts_with(canon(repo.git_dir())));
        Ok(Self {
            in_work_tree: prefix.is_some(),
            prefix: prefix.map(Path::to_path_buf).unwrap_or_default(),
            work,
            cwd,
        })
    }

    pub(super) fn show_toplevel(&self) -> CliResult<()> {
        let Some(work) = &self.work else {
            return Err(CliError::fatal("this operation must be run in a work tree"));
        };
        // The bytes of the path on Unix (a `\xff` stays).
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::ffi::OsStrExt;
            std::io::stdout().write_all(&[work.as_os_str().as_bytes(), b"\n"].concat())?;
        }
        #[cfg(not(unix))]
        println!("{}", shown(work));
        Ok(())
    }

    /// Outside the work tree git prints its path, and without one nothing (measured: stock
    /// git 2.43.0).
    pub(super) fn show_cdup(&self) {
        match &self.work {
            Some(_) if self.in_work_tree => {
                println!("{}", "../".repeat(self.prefix.components().count()));
            }
            Some(work) => println!("{}", shown(work)),
            None => {}
        }
    }
}

/// A path as git prints it: on Windows without the `\\?\` prefix and with forward slashes
/// (Git for Windows prints `C:/...`).
fn shown(path: &Path) -> String {
    let path = path.display().to_string();
    if cfg!(windows) {
        crate::cmd::shared::normalize_windows_symlink_target(&path)
    } else {
        path
    }
}
