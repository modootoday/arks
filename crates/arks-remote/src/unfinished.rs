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

/// What a clone puts into a directory.
enum Use<'a> {
    /// A work tree with its repository in `.git`.
    WorkTree,
    /// A work tree with a file `.git` of this text.
    Linked(&'a str),
    /// The repository itself.
    Repository,
}

/// Write a file that is not there yet, whole or not at all.
fn write_new(path: &Path, text: &str) -> io::Result<()> {
    let mut new = fs::OpenOptions::new();
    let mut file = new.write(true).create_new(true).open(path)?;
    let written = file.write_all(text.as_bytes());
    drop(file);
    if written.is_err() {
        let _ = fs::remove_file(path);
    }
    written
}

/// Make the directory `path` or take it when it is empty. Whoever makes `.git` in it has it, for
/// every use, so that clones of different kinds do not share it either.
fn take(clone: u64, path: &Path, used: Use) -> io::Result<Dir> {
    let made = make(path)?;
    let full = |except: &str| -> io::Result<bool> {
        let mut entries = fs::read_dir(path)?;
        Ok(entries.any(|e| e.is_ok_and(|e| e.file_name() != except)))
    };
    let taken = || io::Error::from(io::ErrorKind::AlreadyExists);
    if full("")? {
        return Err(taken());
    }
    let mark = path.join(".git");
    let marked = match used {
        Use::Linked(text) => write_new(&mark, text),
        _ => fs::create_dir(&mark),
    };
    if let Err(e) = marked {
        // Another clone may have the directory that this one made.
        if made && e.kind() != io::ErrorKind::AlreadyExists {
            let _ = fs::remove_dir(path);
        }
        return Err(e);
    }
    // A repository in `path` has no `.git` any more.
    let is_free = full(".git").and_then(|is_full| if is_full { Err(taken()) } else { Ok(()) });
    let dir = is_free.and_then(|()| finish(clone, path, &mark, &used, made));
    if dir.is_err() {
        let _ = fs::remove_dir(&mark).or_else(|_| fs::remove_file(&mark));
        if made {
            // Not when something else lies in it.
            let _ = fs::remove_dir(path);
        }
    }
    dir
}

/// The second half of [`take`]. After an error `.git` is still there and `HEAD` is not.
fn finish(clone: u64, path: &Path, mark: &Path, used: &Use, made: bool) -> io::Result<Dir> {
    let dir = Dir {
        clone,
        path: std::path::absolute(path)?,
        is: Identity::of(path)?,
        made,
    };
    if matches!(used, Use::Repository) {
        let head = path.join("HEAD");
        write_new(&head, "ref: refs/heads/main\n")?;
        fs::remove_dir(mark).inspect_err(|_| {
            let _ = fs::remove_file(&head);
        })?;
    }
    Ok(dir)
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
    /// there and empty. The directories above the target are made as well. Of several clones at
    /// once one gets a directory; the others end with [`io::ErrorKind::AlreadyExists`] and leave
    /// it alone.
    pub fn start(dest: &Path, git_dir: &Path) -> io::Result<Self> {
        let this = Self(NEXT.fetch_add(1, Ordering::Relaxed));
        let mut dirs = dirs();
        if let Some(above) = dest.parent() {
            fs::create_dir_all(above)?;
        }
        let link = format!("gitdir: {}\n", git_dir.display());
        let (used, beside) = if git_dir == dest {
            (Use::Repository, false)
        } else if git_dir == dest.join(".git") {
            (Use::WorkTree, false)
        } else {
            (Use::Linked(&link), true)
        };
        dirs.push(take(this.0, dest, used).map_err(|e| taken("destination", dest, e))?);
        if beside {
            let place = take(this.0, git_dir, Use::Repository);
            dirs.push(place.map_err(|e| taken("repository", git_dir, e))?);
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
        let (made, there) = (tmp.path().join("up/made"), tmp.path().join("there"));
        fs::create_dir(&there).unwrap();
        for dir in [&made, &there] {
            let clone = start(dir).unwrap();
            fs::create_dir(dir.join("d")).unwrap();
            fs::write(dir.join("d/f"), "1").unwrap();
            drop(clone);
        }
        assert!(!made.exists() && tmp.path().join("up").is_dir());
        assert_eq!(fs::read_dir(&there).unwrap().count(), 0);
    }

    #[test]
    fn a_directory_with_a_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (full, dest) = (tmp.path().join("full"), tmp.path().join("t"));
        fs::create_dir(&full).unwrap();
        fs::write(full.join("mine"), "1").unwrap();
        for (dest, git_dir) in [
            (&full, &full.join(".git")),
            (&full, &full),
            (&full, &dest),
            (&dest, &full),
        ] {
            let e = UnfinishedClone::start(dest, git_dir).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read_dir(&full).unwrap().count(), 1);
            assert!(!tmp.path().join("t").exists());
        }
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
            (&git_dir, &git_dir.join(".git")),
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
