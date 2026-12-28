//! What a patch makes of the files, before the first of them is written.
//!
//! A rename takes the file as it was before the patch, also when another part of the patch has
//! given its name to another file by then: two files can change their names with each other. A
//! change or a removal goes on from what the patch has made of the file so far. The files that go
//! are removed first and the others are written after that, so a name that was free for a moment
//! only is there at the end. Measured with git 2.43.0 and 2.56.1.
//!
//! Cite: <https://git-scm.com/docs/git-apply>.

use arks_object::FilePatch;
use std::collections::{HashMap, HashSet};

/// The contents and the mode of a file.
type File = (Vec<u8>, u32);

/// What a change of a file goes on from.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Start {
    /// The file as it is in the work tree or in the index.
    Untouched,
    /// These contents.
    Made(Vec<u8>),
    /// Nothing: the patch has renamed or removed the file.
    Gone,
}

/// The files as the parts of the patches that are read so far leave them.
#[derive(Default)]
pub(super) struct Patched {
    /// What the patch files before this one leave, and the place of each in the order of writing.
    before: HashMap<String, (usize, Option<File>)>,
    written: usize,
    /// What stands under a name now, by this patch file.
    now: HashMap<String, Option<Vec<u8>>>,
    going: Vec<String>,
    made: Vec<(String, File)>,
    /// Names that this patch file takes from a file: another one can have them.
    let_go: HashSet<String>,
}

impl Patched {
    /// The start of a change of `path`; `renames` when the file gets another name.
    pub(super) fn start(&self, path: &str, renames: bool) -> Start {
        let now = match self.now.get(path) {
            Some(Some(_)) if renames => None,
            now => now.cloned(),
        };
        let earlier = || {
            let (_, file) = self.before.get(path)?;
            Some(file.as_ref().map(|(bytes, _)| bytes.clone()))
        };
        match now.or_else(earlier) {
            None => Start::Untouched,
            Some(Some(bytes)) => Start::Made(bytes),
            Some(None) => Start::Gone,
        }
    }

    pub(super) fn remove(&mut self, path: &str) {
        self.now.insert(path.to_owned(), None);
        self.going.push(path.to_owned());
    }

    pub(super) fn make(&mut self, path: &str, bytes: Vec<u8>, mode: u32) {
        self.now.insert(path.to_owned(), Some(bytes.clone()));
        self.made.push((path.to_owned(), (bytes, mode)));
    }

    /// Whether `path` is free for a file with a new name; `None` when that is for the work tree
    /// and the index to say.
    pub(super) fn is_free(&self, path: &str) -> Option<bool> {
        if self.let_go.contains(path) {
            return Some(true);
        }
        self.before.get(path).map(|(_, file)| file.is_none())
    }

    /// The next parts are `files`, from another patch file: they find the files as the one before
    /// leaves them.
    pub(super) fn next_patch(&mut self, files: &[FilePatch]) {
        self.close();
        let freed = files.iter().filter(|file| file.old_path != file.new_path);
        self.let_go = freed.filter_map(|file| file.old_path.clone()).collect();
    }

    fn close(&mut self) {
        self.now.clear();
        let removed = std::mem::take(&mut self.going).into_iter();
        let made = std::mem::take(&mut self.made).into_iter();
        let removed = removed.map(|path| (path, None));
        for (path, file) in removed.chain(made.map(|(path, file)| (path, Some(file)))) {
            self.written += 1;
            self.before.insert(path, (self.written, file));
        }
    }

    /// What to write, each path once: the files to remove come first.
    pub(super) fn results(mut self) -> Vec<(String, Option<File>)> {
        self.close();
        let mut results: Vec<_> = self.before.into_iter().collect();
        results.sort_by_key(|(_, (at, file))| (file.is_some(), *at));
        let results = results.into_iter();
        results.map(|(path, (_, file))| (path, file)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{Patched, Start};

    fn rename(patched: &mut Patched, from: &str, to: &str, bytes: &[u8]) {
        patched.remove(from);
        patched.make(to, bytes.to_vec(), 0o100_644);
    }

    #[test]
    fn two_files_change_their_names() {
        let mut patched = Patched::default();
        assert_eq!(patched.start("f", true), Start::Untouched);
        rename(&mut patched, "f", "g", b"f");
        assert_eq!(patched.start("g", true), Start::Untouched);
        assert_eq!(patched.start("g", false), Start::Made(b"f".to_vec()));
        rename(&mut patched, "g", "f", b"g");
        let file = |bytes: &[u8]| Some((bytes.to_vec(), 0o100_644));
        let expected = [("g".to_owned(), file(b"f")), ("f".to_owned(), file(b"g"))];
        assert_eq!(patched.results(), expected);
    }

    #[test]
    fn the_next_patch_file_starts_from_the_last_one() {
        let mut patched = Patched::default();
        rename(&mut patched, "f", "n", b"f");
        patched.next_patch(&[]);
        assert_eq!(patched.start("f", true), Start::Gone);
        assert_eq!(patched.is_free("f"), Some(true));
        assert_eq!(patched.is_free("n"), Some(false));
        assert_eq!(patched.is_free("m"), None);
        assert_eq!(patched.start("n", true), Start::Made(b"f".to_vec()));
        rename(&mut patched, "n", "m", b"f");
        let names = patched.results().into_iter();
        let names: Vec<_> = names.map(|(name, file)| (name, file.is_some())).collect();
        let expected = [("f", false), ("n", false), ("m", true)];
        assert_eq!(
            names,
            expected.map(|(name, there)| (name.to_owned(), there))
        );
    }
}
