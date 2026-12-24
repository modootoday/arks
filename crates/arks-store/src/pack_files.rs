//! The files of a pack as other programs see them: whole, or not there.
//!
//! A program that reads the repository takes a pack when its `.idx` is there. So every file
//! is written under a temporary name in the same directory and renamed when it is complete,
//! the `.idx` last; and when a pack goes, its `.idx` goes first.
//!
//! The temporary names begin with `tmp_` and have no `.pack` or `.idx` at the end. What a
//! killed program leaves under such a name is no pack for anybody, and `gc` and `prune`
//! clear it by its age.
//!
//! Primary: <https://git-scm.com/docs/gitrepository-layout>,
//! <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corefsync>

use std::ffi::OsString;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What of a pack is flushed to the disk before it gets its name (`core.fsync`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flush {
    /// The `.pack` file.
    pub pack: bool,
    /// Its indexes and bitmaps.
    pub metadata: bool,
}

impl Default for Flush {
    /// Without `core.fsync`: all files of a pack.
    fn default() -> Self {
        Self {
            pack: true,
            metadata: true,
        }
    }
}

impl Flush {
    const NOTHING: Self = Self {
        pack: false,
        metadata: false,
    };

    /// Read a value of `core.fsync`; `None` when it is not set.
    ///
    /// `pack` stands for the indexes as well, and what is named without `-` wins.
    pub fn from_setting(value: Option<&str>) -> Self {
        let value = value.unwrap_or_default().trim();
        if value == "none" {
            return Self::NOTHING;
        }
        let (start, mut on, mut off) = (Self::default(), Self::NOTHING, Self::NOTHING);
        for item in value.split(|c: char| c == ',' || c.is_whitespace()) {
            let (name, set) = match item.strip_prefix('-') {
                Some(name) => (name, &mut off),
                None => (item, &mut on),
            };
            set.pack |= matches!(name, "pack" | "objects" | "committed" | "added" | "all");
            set.metadata |= matches!(name, "pack" | "pack-metadata" | "derived-metadata" | "all");
        }
        Self {
            pack: (start.pack && !off.pack) || on.pack,
            metadata: (start.metadata && !off.metadata) || on.metadata,
        }
    }
}

/// A file under a temporary name. It is removed when it is dropped before it got its own.
#[derive(Debug)]
pub struct TempFile {
    path: PathBuf,
    armed: bool,
}

impl TempFile {
    /// Make `tmp_<kind>_XXXXXX` in `dir`; the directory is made when it is missing.
    pub fn create(dir: &Path, kind: &str) -> io::Result<(Self, File)> {
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir)?;
        }
        loop {
            let path = dir.join(format!("tmp_{kind}_{}", six_letters()));
            let mut options = fs::OpenOptions::new();
            match options.read(true).write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((Self { path, armed: true }, file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Flush the content when `flush` asks for it and give the file its name. The caller has
    /// closed it.
    ///
    /// A file that has the name already is replaced: a killed program can have left half of
    /// it. Where it cannot be replaced because it is in use, it stays if it is the same.
    pub fn finish(mut self, dest: &Path, flush: bool) -> io::Result<()> {
        if flush {
            let file = fs::OpenOptions::new().write(true).open(&self.path)?;
            file.sync_all()?;
        }
        if let Err(e) = replace(&self.path, dest) {
            let same = same_content(&self.path, dest).unwrap_or(false);
            return if same { Ok(()) } else { Err(e) };
        }
        self.armed = false;
        Ok(())
    }
}

fn replace(new: &Path, dest: &Path) -> io::Result<()> {
    let done = fs::rename(new, dest);
    #[cfg(windows)]
    if done.is_err() {
        return replace_read_only(new, dest).unwrap_or(done);
    }
    done
}

/// Windows refuses to replace a file that is read-only, and git makes the files of a pack so.
/// Git replaces them. `None`: `dest` is not read-only, or cannot be changed.
#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)] // Unix gives write access to all; not here.
fn replace_read_only(new: &Path, dest: &Path) -> Option<io::Result<()>> {
    let before = fs::metadata(dest).ok()?.permissions();
    if !before.readonly() {
        return None;
    }
    let mut writable = before.clone();
    writable.set_readonly(false);
    fs::set_permissions(dest, writable).ok()?;
    let done = fs::rename(new, dest);
    if done.is_err() {
        let _ = fs::set_permissions(dest, before);
    }
    Some(done)
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (a, b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (BufReader::new(a), BufReader::new(b));
    loop {
        let (x, y) = (a.fill_buf()?, b.fill_buf()?);
        let n = x.len().min(y.len());
        if n == 0 {
            return Ok(x.len() == y.len());
        }
        if x[..n] != y[..n] {
            return Ok(false);
        }
        a.consume(n);
        b.consume(n);
    }
}

fn six_letters() -> String {
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    // Every `RandomState` has keys of its own.
    let mut left = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let mut name = String::with_capacity(6);
    for _ in 0..6 {
        name.push(char::from(LETTERS[(left % LETTERS.len() as u64) as usize]));
        left /= LETTERS.len() as u64;
    }
    name
}

/// The `.pack` that [`place_pack`] gives its name.
#[derive(Debug)]
pub enum PackContent<'a> {
    /// The whole pack in memory.
    Bytes(&'a [u8]),
    /// Already written to a temporary file in the directory of the pack.
    Written(TempFile),
}

/// `<base>.<ext>`; `base` is the path of a pack without its ending.
fn named(base: &Path, ext: &str) -> PathBuf {
    let mut name = OsString::from(base);
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

/// Write `bytes` to `dest` under a temporary name `tmp_<kind>_XXXXXX`, then rename.
pub fn place_whole(dest: &Path, kind: &str, bytes: &[u8], flush: bool) -> io::Result<()> {
    write_temp(dest, kind, bytes)?.finish(dest, flush)
}

fn write_temp(dest: &Path, kind: &str, bytes: &[u8]) -> io::Result<TempFile> {
    let (temp, mut file) = TempFile::create(dest.parent().unwrap_or(Path::new("")), kind)?;
    file.write_all(bytes)?;
    Ok(temp)
}

/// Put the files of the pack `<base>.pack` in place. `others` are further files by their
/// ending, such as `rev`. All are complete before the first one gets its name.
pub fn place_pack(
    base: &Path,
    pack: PackContent<'_>,
    others: &[(&str, &[u8])],
    idx: &[u8],
    flush: Flush,
) -> io::Result<()> {
    let dest = named(base, "pack");
    let temp = match pack {
        PackContent::Bytes(bytes) => write_temp(&dest, "pack", bytes)?,
        PackContent::Written(temp) => temp,
    };
    let mut ready = vec![(temp, dest, flush.pack)];
    for (ext, bytes) in others.iter().chain(std::iter::once(&("idx", idx))) {
        let dest = named(base, ext);
        let temp = write_temp(&dest, ext, bytes)?;
        ready.push((temp, dest, flush.metadata));
    }
    for (temp, dest, flush) in ready {
        temp.finish(&dest, flush)?;
    }
    Ok(())
}

/// Remove the pack `<base>.pack` with its other files, the `.idx` first: without it the
/// pack counts for nobody. When the `.idx` cannot be removed, the pack stays as it is.
pub fn remove_pack(base: &Path) {
    match fs::remove_file(named(base, "idx")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return,
        _ => {}
    }
    for ext in ["pack", "rev", "bitmap", "mtimes", "promisor", "keep"] {
        let _ = fs::remove_file(named(base, ext));
    }
}

/// Remove what killed programs left under temporary names, when it was last written at
/// `until` or before: `tmp_*` in `objects/` and `objects/pack/`, and `tmp_obj_*` beside the
/// loose objects.
pub fn clear_leftovers(objects_dir: &Path, until: SystemTime) {
    let mut dirs = vec![
        (objects_dir.to_path_buf(), "tmp_"),
        (objects_dir.join("pack"), "tmp_"),
    ];
    for n in 0..=255u8 {
        dirs.push((objects_dir.join(format!("{n:02x}")), "tmp_obj_"));
    }
    for (dir, start) in dirs {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let old = |m: fs::Metadata| m.is_file() && m.modified().is_ok_and(|t| t <= until);
            if entry.file_name().to_string_lossy().starts_with(start)
                && entry.metadata().is_ok_and(old)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Whether `bytes` are a whole `.idx` of version 1. That one has no signature: 256 counts,
/// then an offset and a name for each object, then two checksums.
pub(crate) fn is_index_version_1(bytes: &[u8]) -> bool {
    let Some(last) = bytes.get(1020..1024) else {
        return false;
    };
    let count = last.iter().fold(0, |n, b| (n << 8) | usize::from(*b));
    [20, 32]
        .into_iter()
        .any(|hash| bytes.len() == 1024 + count * (4 + hash) + 2 * hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_setting_starts_from_the_default() {
        let flush = |value| {
            let f = Flush::from_setting(value);
            (f.pack, f.metadata)
        };
        // As git 2.43.0 and 2.56.1 flush the files of `repack`.
        assert_eq!(flush(None), (true, true));
        assert_eq!(flush(Some("")), (true, true));
        assert_eq!(flush(Some("none")), (false, false));
        assert_eq!(flush(Some("pack")), (true, true));
        assert_eq!(flush(Some("-pack")), (false, false));
        assert_eq!(flush(Some("objects")), (true, true));
        assert_eq!(flush(Some("-objects")), (false, true));
        assert_eq!(flush(Some("-committed")), (false, true));
        assert_eq!(flush(Some("index")), (true, true));
        assert_eq!(flush(Some("-pack-metadata")), (true, false));
        assert_eq!(flush(Some("-derived-metadata")), (true, false));
        assert_eq!(flush(Some("none,pack")), (true, true));
        assert_eq!(flush(Some("pack,none")), (true, true));
        assert_eq!(flush(Some("all,-pack")), (true, true));
        assert_eq!(flush(Some("-pack,pack")), (true, true));
        assert_eq!(flush(Some("bogus")), (true, true));
    }

    #[test]
    fn a_pack_leaves_only_its_own_names() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().join("pack");
        let base = dir.join("pack-1.2");
        let (temp, mut file) = TempFile::create(&dir, "pack").unwrap();
        let first = names(&dir).remove(0);
        assert!(
            first.starts_with("tmp_pack_") && first.len() == 15,
            "{first}"
        );
        file.write_all(b"pack").unwrap();
        drop(file);
        let pack = PackContent::Written(temp);
        place_pack(&base, pack, &[("rev", b"rev")], b"idx", Flush::default()).unwrap();
        let all = ["pack-1.2.idx", "pack-1.2.pack", "pack-1.2.rev"];
        assert_eq!(names(&dir), all);
        assert_eq!(fs::read(dir.join(all[0])).unwrap(), b"idx");
        assert_eq!(fs::read(dir.join(all[1])).unwrap(), b"pack");
        remove_pack(&base);
        assert!(names(&dir).is_empty());
    }

    #[test]
    fn half_a_pack_under_the_same_name_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("pack-1");
        fs::write(named(&base, "pack"), b"pa").unwrap();
        fs::write(named(&base, "idx"), b"").unwrap();
        place_pack(
            &base,
            PackContent::Bytes(b"pack"),
            &[],
            b"idx",
            Flush::NOTHING,
        )
        .unwrap();
        assert_eq!(fs::read(named(&base, "pack")).unwrap(), b"pack");
        assert_eq!(fs::read(named(&base, "idx")).unwrap(), b"idx");
    }

    /// Git makes the files of a pack read-only, and another program may have them open.
    #[test]
    fn a_read_only_file_is_replaced_also_while_it_is_open() {
        let dir = tempfile::tempdir().unwrap();
        for (n, open) in [false, true].into_iter().enumerate() {
            let base = dir.path().join(format!("pack-{n}"));
            let files = ["pack", "idx"].map(|ext| named(&base, ext));
            for file in &files {
                fs::write(file, b"other").unwrap();
                let mut rights = fs::metadata(file).unwrap().permissions();
                rights.set_readonly(true);
                fs::set_permissions(file, rights).unwrap();
            }
            let held = open.then(|| files.each_ref().map(|file| File::open(file).unwrap()));
            let pack = PackContent::Bytes(b"pack");
            place_pack(&base, pack, &[], b"idx", Flush::NOTHING).unwrap();
            drop(held);
            assert_eq!(fs::read(&files[0]).unwrap(), b"pack", "open: {open}");
            assert_eq!(fs::read(&files[1]).unwrap(), b"idx", "open: {open}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_replaced_counts_only_when_it_is_the_same() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let writable = |mode| {
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
        };
        let dest = dir.path().join("multi-pack-index");
        fs::write(&dest, b"old index").unwrap();
        for (bytes, expected) in [(b"new index", false), (b"old index", true)] {
            let temp = write_temp(&dest, "midx", bytes).unwrap();
            writable(0o500);
            let refused = fs::rename(&temp.path, &dest).is_err();
            let done = temp.finish(&dest, false);
            writable(0o700);
            // The rights of a directory do not hold for every user.
            if refused {
                assert_eq!(done.is_ok(), expected);
                assert_eq!(fs::read(&dest).unwrap(), b"old index");
            }
        }
    }

    #[test]
    fn nothing_stays_of_a_pack_that_cannot_be_placed() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("pack-1");
        // A directory has the name of the `.rev`: the `.idx` must not appear after that.
        fs::create_dir(named(&base, "rev")).unwrap();
        fs::write(named(&base, "rev").join("file"), b"").unwrap();
        let pack = PackContent::Bytes(b"pack");
        assert!(place_pack(&base, pack, &[("rev", b"rev")], b"idx", Flush::NOTHING).is_err());
        assert_eq!(names(dir.path()), ["pack-1.pack", "pack-1.rev"]);
    }

    #[test]
    fn a_pack_whose_index_stays_is_not_touched() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("pack-1");
        fs::create_dir(named(&base, "idx")).unwrap();
        fs::write(named(&base, "pack"), b"pack").unwrap();
        remove_pack(&base);
        assert_eq!(names(dir.path()), ["pack-1.idx", "pack-1.pack"]);
    }

    #[test]
    fn only_a_whole_index_of_version_1_is_one() {
        let mut idx = vec![0; 1024 + 24 + 40];
        idx[1023] = 1;
        assert!(is_index_version_1(&idx));
        assert!(!is_index_version_1(&idx[..1040]));
        assert!(!is_index_version_1(b""));
        assert!(!is_index_version_1(b"not an index"));
        let empty = vec![0; 1024 + 40];
        assert!(is_index_version_1(&empty));
    }

    #[test]
    fn leftovers_go_by_age_and_name() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("pack");
        fs::create_dir(&pack).unwrap();
        for path in [dir.path().join("tmp_obj_a"), pack.join("tmp_pack_a")] {
            fs::write(path, b"x").unwrap();
        }
        fs::write(pack.join("pack-1.pack"), b"x").unwrap();
        let now = SystemTime::now();
        clear_leftovers(dir.path(), now - Duration::from_secs(3600));
        assert_eq!(names(&pack), ["pack-1.pack", "tmp_pack_a"]);
        clear_leftovers(dir.path(), now + Duration::from_secs(3600));
        assert_eq!(names(&pack), ["pack-1.pack"]);
        assert_eq!(names(dir.path()), ["pack"]);
    }
}
