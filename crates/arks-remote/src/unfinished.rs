//! The directories of a clone that is not finished. A clone that fails, or that is
//! ended from outside, removes the directory that it made and empties the one that
//! was there and empty.
//!
//! Measured with git 2.43.0 and 2.56.1: directories made above the target stay, and
//! a clone whose checkout fails keeps the repository.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Every directory of an unfinished clone in this process.
static DIRS: Mutex<Vec<Dir>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(0);
/// Set when the process is about to end by a signal.
static ENDING: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
struct Dir {
    clone: u64,
    path: PathBuf,
    /// The directory that `path` led to when it was taken.
    is: Identity,
    /// Whether this clone made it.
    made: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Identity {
    real: PathBuf,
    #[cfg(unix)]
    number: (u64, u64),
}

impl Identity {
    fn of(path: &Path) -> io::Result<Self> {
        Ok(Self {
            real: path.canonicalize()?,
            #[cfg(unix)]
            number: {
                use std::os::unix::fs::MetadataExt;
                let m = fs::metadata(path)?;
                (m.dev(), m.ino())
            },
        })
    }
}

impl Dir {
    /// Remove or empty the directory, if `path` still leads to it.
    fn clear(&self) {
        // Another thread may still write into it.
        for _ in 0..50 {
            if Identity::of(&self.path).ok().as_ref() != Some(&self.is) {
                return;
            }
            let done = if self.made {
                fs::remove_dir_all(&self.is.real)
            } else {
                empty(&self.is.real)
            };
            if done.is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn empty(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            // On Windows a link to a directory goes as a directory.
            fs::remove_file(entry.path()).or_else(|e| {
                if cfg!(windows) {
                    fs::remove_dir(entry.path())
                } else {
                    Err(e)
                }
            })?;
        }
    }
    Ok(())
}

fn dirs() -> MutexGuard<'static, Vec<Dir>> {
    DIRS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Make a directory; `false` when it is there already.
fn make(path: &Path) -> io::Result<bool> {
    match fs::create_dir(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(false),
        Err(e) => Err(e),
    }
}

/// Write a file that must not be there: who makes it has its directory.
fn claim(file: &Path, text: &str) -> io::Result<()> {
    let mut new = fs::OpenOptions::new();
    new.write(true)
        .create_new(true)
        .open(file)?
        .write_all(text.as_bytes())
}

/// Make the directory or take it as it is. `None`: it has something in it, and stays.
fn take(
    clone: u64,
    path: &Path,
    claim: impl FnOnce() -> io::Result<()>,
) -> io::Result<Option<Dir>> {
    let made = make(path)?;
    let empty = made || fs::read_dir(path)?.next().is_none();
    if let Err(e) = claim() {
        // Another clone may have taken the directory that this one made.
        if made && e.kind() != io::ErrorKind::AlreadyExists {
            let _ = fs::remove_dir(path);
        }
        return Err(e);
    }
    if !empty {
        return Ok(None);
    }
    Ok(Some(Dir {
        clone,
        path: std::path::absolute(path)?,
        is: Identity::of(path)?,
        made,
    }))
}

fn taken(what: &str, path: &Path, e: io::Error) -> io::Error {
    if e.kind() != io::ErrorKind::AlreadyExists {
        return e;
    }
    let path = path.display();
    let text = format!("{what} path '{path}' already exists and is not an empty directory.");
    io::Error::new(e.kind(), text)
}

/// A clone that is not finished. Dropped without [`UnfinishedClone::keep`], it takes
/// its directories back.
#[derive(Debug)]
pub struct UnfinishedClone(u64);

impl UnfinishedClone {
    /// Make the target `dest` and the directory `git_dir` of its repository, or take one that is
    /// there. The directories above the target are made as well. Of several clones at once one
    /// gets the target; the others end with [`io::ErrorKind::AlreadyExists`] and leave it alone.
    /// A directory with something in it is left alone, also when the clone fails.
    pub fn start(dest: &Path, git_dir: &Path) -> io::Result<Self> {
        let this = Self(NEXT.fetch_add(1, Ordering::Relaxed));
        let mut dirs = dirs();
        if let Some(above) = dest.parent() {
            fs::create_dir_all(above)?;
        }
        let head = || claim(&git_dir.join("HEAD"), "ref: refs/heads/main\n");
        let inside = git_dir == dest || git_dir == dest.join(".git");
        let target = take(this.0, dest, || {
            if inside {
                make(git_dir)?;
                head()
            } else {
                let link = format!("gitdir: {}\n", git_dir.display());
                claim(&dest.join(".git"), &link)
            }
        });
        dirs.extend(target.map_err(|e| taken("destination", dest, e))?);
        if !inside {
            let place = take(this.0, git_dir, head);
            dirs.extend(place.map_err(|e| taken("repository", git_dir, e))?);
        }
        Ok(this)
    }

    /// The repository is complete: what follows does not take it back.
    pub fn keep(self) {
        dirs().retain(|d| d.clone != self.0);
        wait_for_the_end();
    }
}

impl Drop for UnfinishedClone {
    fn drop(&mut self) {
        let mut dirs = dirs();
        for dir in dirs.iter().rev().filter(|d| d.clone == self.0) {
            dir.clear();
        }
        dirs.retain(|d| d.clone != self.0);
        drop(dirs);
        wait_for_the_end();
    }
}

/// Go no further when a signal ends the process, so that it ends by that signal.
fn wait_for_the_end() {
    if ENDING.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// Say that a signal ends the process. May be called in a signal handler.
pub fn clones_are_ending() {
    ENDING.store(true, Ordering::SeqCst);
}

/// Take back the directories of every clone that is not finished.
pub fn clear_unfinished_clones() {
    let mut dirs = dirs();
    for dir in dirs.iter().rev() {
        dir.clear();
    }
    dirs.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(dest: &Path) -> io::Result<UnfinishedClone> {
        UnfinishedClone::start(dest, &dest.join(".git"))
    }

    #[test]
    fn takes_back_what_it_made_and_empties_what_was_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let (made, there, full) = (
            tmp.path().join("up/made"),
            tmp.path().join("there"),
            tmp.path().join("full"),
        );
        fs::create_dir(&there).unwrap();
        fs::create_dir(&full).unwrap();
        fs::write(full.join("mine"), "1").unwrap();
        for dir in [&made, &there, &full] {
            let clone = start(dir).unwrap();
            fs::create_dir(dir.join("d")).unwrap();
            fs::write(dir.join("d/f"), "1").unwrap();
            drop(clone);
        }
        assert!(!made.exists() && tmp.path().join("up").is_dir());
        assert_eq!(fs::read_dir(&there).unwrap().count(), 0);
        assert!(full.join("mine").is_file());
    }

    #[test]
    fn takes_back_a_repository_in_or_beside_the_target() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("t");
        for git_dir in [dest.join("g"), tmp.path().join("g"), dest.clone()] {
            drop(UnfinishedClone::start(&dest, &git_dir).unwrap());
            assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0, "{git_dir:?}");
        }
    }

    #[test]
    fn a_taken_place_is_left_to_its_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let (dest, other) = (tmp.path().join("t"), tmp.path().join("u"));
        let git_dir = tmp.path().join("g");
        let owner = UnfinishedClone::start(&dest, &git_dir).unwrap();
        for (dest, git_dir) in [
            (&dest, &dest.join(".git")),
            (&dest, &other),
            (&other, &git_dir),
            (&git_dir, &git_dir),
        ] {
            let e = UnfinishedClone::start(dest, git_dir).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert!(!other.exists());
        }
        owner.keep();
        assert!(dest.join(".git").is_file() && git_dir.join("HEAD").is_file());
    }

    #[test]
    fn keeps_a_finished_clone() {
        let tmp = tempfile::tempdir().unwrap();
        let made = tmp.path().join("made");
        let clone = start(&made).unwrap();
        fs::write(made.join("f"), "1").unwrap();
        clone.keep();
        assert!(made.join("f").is_file());
    }

    #[test]
    fn leaves_another_directory_under_the_name() {
        let tmp = tempfile::tempdir().unwrap();
        let made = tmp.path().join("made");
        let clone = start(&made).unwrap();
        fs::rename(&made, tmp.path().join("moved")).unwrap();
        fs::create_dir(&made).unwrap();
        fs::write(made.join("other"), "1").unwrap();
        drop(clone);
        #[cfg(unix)]
        assert!(made.join("other").is_file());
        assert!(tmp.path().join("moved").is_dir());
    }
}
