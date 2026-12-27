//! Writing a configuration file under git's lock.
//!
//! Measured with git 2.43.0 and 2.56.1: a command that changes a configuration file makes
//! `<file>.lock` first, which only one process can do. While the lock is there, every other
//! command that wants to change the file ends without a change.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Links that are followed before the last one is taken as the file itself.
const MAX_LINKS: usize = 40;

/// The right to write one configuration file. The lock goes when this is dropped.
#[derive(Debug)]
pub struct ConfigLock {
    /// The file behind every link.
    target: PathBuf,
    lock: PathBuf,
    /// The open lock file; `None` once it has become the file.
    file: Option<fs::File>,
    durable: bool,
}

impl ConfigLock {
    /// Creates `<path>.lock`, or that of the file that `path` leads to when it is a link:
    /// measured, git locks and changes that file, and the link stays. See [`Self::beside`] for
    /// the rest.
    pub fn behind_links(path: &Path) -> io::Result<Self> {
        Self::beside(&link_target(path))
    }

    /// Creates `<path>.lock`. An error of the kind `AlreadyExists` means that another process
    /// holds it. Read the file only after this, with [`Self::text`]: what was read before may
    /// be older than what the last holder of the lock wrote.
    pub fn beside(path: &Path) -> io::Result<Self> {
        let target = path.to_path_buf();
        let mut lock = target.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)?;
        Ok(Self {
            target,
            lock,
            file: Some(file),
            durable: false,
        })
    }

    /// Wait for the disk before the new text takes the place of the old one.
    pub fn durable(mut self, durable: bool) -> Self {
        self.durable = durable;
        self
    }

    /// The bytes of the file; empty if there is none.
    pub fn text(&self) -> io::Result<Vec<u8>> {
        match fs::read(&self.target) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            read => read,
        }
    }

    /// Writes `text` into the file and gives the lock back.
    pub fn write(self, text: &[u8]) -> io::Result<()> {
        fs::write(&self.target, text)
    }

    /// Puts `text` in the place of the file: the lock gets the text and the name of the file.
    pub fn replace(mut self, text: &[u8]) -> io::Result<()> {
        let Some(mut file) = self.file.take() else {
            return Ok(());
        };
        let moved = file.write_all(text).and_then(|()| {
            if self.durable {
                file.sync_all()
            } else {
                Ok(())
            }
        });
        // Closed first: Windows does not rename an open file.
        drop(file);
        let moved = moved.and_then(|()| rename(&self.lock, &self.target));
        if moved.is_err() {
            let _ = fs::remove_file(&self.lock);
        }
        moved
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file);
            let _ = fs::remove_file(&self.lock);
        }
    }
}

/// The file behind the link `path`, also one that is not there yet; without a link, `path`.
pub fn link_target(path: &Path) -> PathBuf {
    let mut at = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        let Ok(named) = fs::read_link(&at) else {
            return at;
        };
        at = at.parent().unwrap_or(Path::new("")).join(named);
    }
    path.to_path_buf()
}

/// On Windows a file that another process has open for a moment cannot be replaced.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let mut moved = fs::rename(from, to);
    if cfg!(windows) {
        for wait in 1..=16 {
            let busy = matches!(&moved, Err(why) if why.kind() == io::ErrorKind::PermissionDenied
                || why.raw_os_error() == Some(32));
            if !busy || to.is_dir() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(wait));
            moved = fs::rename(from, to);
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_holds_the_lock_and_it_goes_with_its_holder() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let lock = dir.path().join("config.lock");
        let first = ConfigLock::beside(&config).unwrap();
        assert!(first.text().unwrap().is_empty());
        let why = ConfigLock::beside(&config).unwrap_err();
        assert_eq!(why.kind(), io::ErrorKind::AlreadyExists);
        assert!(lock.exists(), "a refused holder leaves the lock");
        drop(first);
        assert!(!lock.exists());
        assert!(!config.exists());
        ConfigLock::beside(&config)
            .unwrap()
            .replace(b"[a]\n")
            .unwrap();
        assert!(!lock.exists());
        assert_eq!(fs::read(&config).unwrap(), b"[a]\n");
        ConfigLock::beside(&config)
            .unwrap()
            .write(b"[b]\n")
            .unwrap();
        assert!(!lock.exists());
        assert_eq!(fs::read(&config).unwrap(), b"[b]\n");
    }

    #[test]
    fn a_text_that_cannot_take_the_place_leaves_no_lock() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        fs::create_dir(&config).unwrap();
        fs::write(config.join("inside"), "").unwrap();
        let held = ConfigLock::beside(&config).unwrap();
        assert!(held.replace(b"[a]\n").is_err());
        assert!(!dir.path().join("config.lock").exists());
        assert!(config.join("inside").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_stays_and_its_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        fs::create_dir(path("sub")).unwrap();
        std::os::unix::fs::symlink("sub/mid", path("config")).unwrap();
        std::os::unix::fs::symlink("real", path("sub/mid")).unwrap();
        let held = ConfigLock::behind_links(&path("config")).unwrap();
        assert!(path("sub/real.lock").exists());
        held.replace(b"[a]\n").unwrap();
        assert!(path("config").is_symlink() && path("sub/mid").is_symlink());
        assert_eq!(fs::read(path("sub/real")).unwrap(), b"[a]\n");

        std::os::unix::fs::symlink("round", path("round")).unwrap();
        ConfigLock::behind_links(&path("round")).unwrap();
        assert!(!path("round.lock").exists());
    }
}
