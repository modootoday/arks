//! Put a finished file below `objects/`, whatever happens to its directory meanwhile.
//!
//! `git gc`, `git prune` and `git prune-packed` remove `objects/xx` when its last object
//! has gone into a pack, and `gc` starts by itself after some commands. A writer that has
//! just seen the directory can find it gone when it creates the file.
//!
//! Primary: <https://git-scm.com/docs/git-gc>, <https://git-scm.com/docs/git-prune-packed>

use crate::ObjectError;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// How often a directory that went away is made again for one file.
const AGAIN: usize = 5;

/// The steps that need the directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Create,
    Rename,
}

/// Write `bytes` to `path` through a temporary file beside it.
///
/// A file that is already at `path` has the same content, because its name is the hash, and
/// stays. The directory is made when it is missing, also when it goes away between two
/// steps; any other error ends the write at once.
pub fn place_file(path: &Path, bytes: &[u8]) -> Result<(), ObjectError> {
    place_with(path, bytes, &mut |_| {})
}

/// [`place_file`]; `before` runs before each step, so that a test can remove the directory.
fn place_with(path: &Path, bytes: &[u8], before: &mut dyn FnMut(Step)) -> Result<(), ObjectError> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("obj");
    // One name per writer, so that writers of the same object never share a file.
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let mut left = AGAIN;
    loop {
        let (step, at, error) = match try_once(path, &tmp, bytes, before) {
            Ok(()) => return Ok(()),
            Err(failed) => failed,
        };
        let _ = std::fs::remove_file(&tmp);
        if path.is_file() {
            return Ok(());
        }
        if error.kind() != io::ErrorKind::NotFound || left == 0 {
            let what = match step {
                Step::Create => "unable to create temporary file",
                Step::Rename => "unable to rename temporary file to",
            };
            return Err(ObjectError::Io(format!("{what} '{}': {error}", shown(at))));
        }
        left -= 1;
        if let Some(dir) = path.parent() {
            match std::fs::create_dir_all(dir) {
                Ok(()) => {}
                // Another writer was faster, or the directory went away again: the next turn
                // finds out.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
                    ) => {}
                Err(e) => {
                    return Err(ObjectError::Io(format!(
                        "unable to create directory '{}': {e}",
                        shown(dir)
                    )));
                }
            }
        }
    }
}

/// `path` from `objects/` on. A server sends the message to its clients, who are not to
/// learn where the repository is.
fn shown(path: &Path) -> String {
    let objects = path.ancestors().find(|p| p.ends_with("objects"));
    let above = objects.and_then(Path::parent);
    let name = above.and_then(|above| path.strip_prefix(above).ok());
    // Elsewhere, as with `GIT_OBJECT_DIRECTORY`: the directory and the file.
    let name = name.map_or_else(
        || {
            path.iter()
                .rev()
                .take(2)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect()
        },
        Path::to_path_buf,
    );
    name.display().to_string()
}

fn try_once<'a>(
    path: &'a Path,
    tmp: &'a Path,
    bytes: &[u8],
    before: &mut dyn FnMut(Step),
) -> Result<(), (Step, &'a Path, io::Error)> {
    before(Step::Create);
    std::fs::write(tmp, bytes).map_err(|e| (Step::Create, tmp, e))?;
    // Another writer was faster.
    if path.is_file() {
        let _ = std::fs::remove_file(tmp);
        return Ok(());
    }
    before(Step::Rename);
    std::fs::rename(tmp, path).map_err(|e| (Step::Rename, path, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A directory for one test; it is removed at the end.
    struct Place(PathBuf);

    impl Place {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("arks-place-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("objects/ab")).unwrap();
            Self(root)
        }

        fn dir(&self) -> PathBuf {
            self.objects().join("ab")
        }

        fn objects(&self) -> PathBuf {
            self.0.join("objects")
        }

        /// The message names the file from `objects/` on, and nothing above.
        fn assert_names(&self, error: &str, what: &str) {
            let above = self.0.file_name().unwrap().to_str().unwrap();
            assert!(!error.contains(above), "{error}");
            let sep = std::path::MAIN_SEPARATOR;
            assert!(error.contains(&format!("{what} 'objects{sep}")), "{error}");
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The names in `dir`.
    fn names(dir: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(dir).unwrap();
        entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn a_directory_that_goes_away_is_made_again() {
        for gone in [Step::Create, Step::Rename] {
            for times in 1..=AGAIN {
                let place = Place::new(&format!("again-{gone:?}-{times}"));
                let path = place.dir().join("cdef");
                let mut left = times;
                place_with(&path, b"content", &mut |step| {
                    if step == gone && left > 0 {
                        left -= 1;
                        std::fs::remove_dir_all(place.dir()).unwrap();
                    }
                })
                .unwrap_or_else(|e| panic!("{gone:?} {times}: {e}"));
                assert_eq!(left, 0);
                assert_eq!(std::fs::read(&path).unwrap(), b"content");
                assert_eq!(names(&place.dir()), ["cdef"], "{gone:?} {times}");
            }
        }
    }

    #[test]
    fn a_directory_that_always_goes_away_ends_the_write() {
        for (gone, words) in [
            (Step::Create, "unable to create temporary file"),
            (Step::Rename, "unable to rename temporary file to"),
        ] {
            let place = Place::new(&format!("always-{gone:?}"));
            let mut tries = 0;
            let error = place_with(&place.dir().join("cdef"), b"content", &mut |step| {
                if step == gone {
                    tries += 1;
                    let _ = std::fs::remove_dir_all(place.dir());
                }
            })
            .unwrap_err()
            .to_string();
            assert_eq!(tries, AGAIN + 1);
            assert!(error.contains("cdef"), "{error}");
            place.assert_names(&error, words);
        }
    }

    #[test]
    fn another_error_is_not_tried_again() {
        let place = Place::new("other");
        // A file in the place of the directory.
        std::fs::write(place.objects().join("cd"), b"").unwrap();
        let mut tries = 0;
        let path = place.objects().join("cd").join("ef01");
        let result = place_with(&path, b"content", &mut |_| tries += 1);
        if cfg!(unix) {
            assert_eq!(tries, 1);
        }
        let error = result.unwrap_err().to_string();
        place.assert_names(&error, "unable to create temporary file");
        assert!(place.objects().join("cd").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_that_cannot_be_made_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let place = Place::new("closed");
        let mode =
            |m| std::fs::set_permissions(place.objects(), std::fs::Permissions::from_mode(m));
        mode(0o555).unwrap();
        // Root may write everywhere.
        let root = std::fs::write(place.objects().join("probe"), b"").is_ok();
        let result = place_file(&place.objects().join("cd").join("ef01"), b"content");
        mode(0o755).unwrap();
        if root {
            return;
        }
        let error = result.unwrap_err().to_string();
        place.assert_names(&error, "unable to create directory");
        assert!(error.contains("Permission denied"), "{error}");
    }

    #[test]
    fn a_file_that_is_there_stays() {
        let place = Place::new("there");
        let path = place.dir().join("cdef");
        // Another writer is faster, and the temporary file of this one is gone.
        place_with(&path, b"second", &mut |step| {
            if step == Step::Rename {
                for name in names(&place.dir()) {
                    std::fs::remove_file(place.dir().join(name)).unwrap();
                }
                std::fs::write(&path, b"first").unwrap();
            }
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        assert_eq!(names(&place.dir()), ["cdef"]);
    }
}
