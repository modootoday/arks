//! What the disk below a repository can do, found by trying it.
//!
//! Primary: `core.fileMode`, `core.ignoreCase`, `core.symlinks` and `core.precomposeUnicode` in
//! <https://git-scm.com/docs/git-config>.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// The abilities that the `core` section of a new repository states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskAbilities {
    /// A file keeps the execute bit that it is given.
    keeps_mode: bool,
    /// A symbolic link can be made.
    has_links: bool,
    /// `NAME` finds the file `name`.
    ignores_case: bool,
    /// macOS only: a name with an accent finds the file whose name has letter and accent apart.
    joins_accents: bool,
}

impl DiskAbilities {
    /// Tries the disk with files of its own in `git_dir`, and removes them.
    ///
    /// # Errors
    ///
    /// When no file can be made in `git_dir`.
    pub fn of(git_dir: &Path) -> io::Result<Self> {
        let trial = Trial::start(git_dir)?;
        Ok(Self {
            keeps_mode: trial.keeps_mode(),
            has_links: trial.has_links(),
            ignores_case: trial.ignores_case(),
            joins_accents: trial.joins_accents(),
        })
    }

    /// The value of `core.filemode`.
    #[must_use]
    pub fn filemode(self) -> &'static str {
        if self.keeps_mode { "true" } else { "false" }
    }

    /// The names and values that `core` has only on a disk that needs them.
    pub fn exceptions(self) -> impl Iterator<Item = (&'static str, &'static str)> {
        [
            (!self.has_links, ("symlinks", "false")),
            (self.ignores_case, ("ignorecase", "true")),
            (self.joins_accents, ("precomposeunicode", "true")),
        ]
        .into_iter()
        .filter_map(|(is_needed, setting)| is_needed.then_some(setting))
    }
}

/// A file that is there for the time of the trial.
struct Trial {
    file: PathBuf,
}

impl Trial {
    fn start(git_dir: &Path) -> io::Result<Self> {
        let mut number = 0;
        loop {
            let file = git_dir.join(format!("disk-trial-{}-{number}", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&file) {
                Ok(_) => return Ok(Self { file }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && number < 100 => number += 1,
                Err(e) => return Err(e),
            }
        }
    }

    #[cfg(unix)]
    fn keeps_mode(&self) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let mode = || fs::metadata(&self.file).map(|meta| meta.permissions().mode());
        let is_kept = || -> io::Result<bool> {
            let turned = mode()? ^ 0o100;
            fs::set_permissions(&self.file, fs::Permissions::from_mode(turned))?;
            Ok(mode()? == turned)
        };
        is_kept().unwrap_or(false)
    }

    #[cfg(not(unix))]
    #[allow(clippy::unused_self)]
    fn keeps_mode(&self) -> bool {
        false
    }

    fn has_links(&self) -> bool {
        let link = self.file.with_extension("link");
        let is_made = make_link(&self.file, &link).is_ok();
        let is_link = fs::symlink_metadata(&link).is_ok_and(|meta| meta.is_symlink());
        if is_made {
            let _ = fs::remove_file(&link);
        }
        is_link
    }

    fn ignores_case(&self) -> bool {
        let name = self.file.file_name().unwrap_or_default().to_string_lossy();
        self.file.with_file_name(name.to_uppercase()).exists()
    }

    fn joins_accents(&self) -> bool {
        if !cfg!(target_os = "macos") {
            return false;
        }
        let apart = self.file.with_extension("a\u{308}");
        let joined = self.file.with_extension("\u{e4}");
        let is_found = fs::write(&joined, "").is_ok() && apart.exists();
        let _ = fs::remove_file(&joined);
        is_found
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
    }
}

#[cfg(unix)]
fn make_link(to: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(to, link)
}

#[cfg(windows)]
fn make_link(to: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(to, link)
}

#[cfg(not(any(unix, windows)))]
fn make_link(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trial_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let first = DiskAbilities::of(dir.path()).unwrap();
        assert_eq!(DiskAbilities::of(dir.path()).unwrap(), first);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(DiskAbilities::of(&dir.path().join("none")).is_err());
    }

    #[test]
    fn only_what_a_disk_lacks_is_named() {
        let full = DiskAbilities {
            keeps_mode: true,
            has_links: true,
            ignores_case: false,
            joins_accents: false,
        };
        assert_eq!(full.filemode(), "true");
        assert_eq!(full.exceptions().count(), 0);
        let least = DiskAbilities {
            keeps_mode: false,
            has_links: false,
            ignores_case: true,
            joins_accents: true,
        };
        assert_eq!(least.filemode(), "false");
        let names: Vec<_> = least.exceptions().map(|(name, _)| name).collect();
        assert_eq!(names, ["symlinks", "ignorecase", "precomposeunicode"]);
    }
}
