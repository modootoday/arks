//! What an entry records of its file.

use crate::IndexEntry;
use crate::checksum::object_format;
use std::fs::Metadata;
use std::time::{SystemTime, UNIX_EPOCH};

/// `(ctime_sec, ctime_nsec, mtime_sec, mtime_nsec)` for an index entry.
/// ctime is the inode change time (`st_ctime`) git records, not the birth
/// time. Cite: <https://git-scm.com/docs/gitformat-index>
pub fn file_times(file: &Metadata) -> (u32, u32, u32, u32) {
    let to_parts = |t: SystemTime| {
        let dur = t.duration_since(UNIX_EPOCH).unwrap_or_default();
        (dur.as_secs() as u32, dur.subsec_nanos())
    };
    let (mtime_sec, mtime_nsec) = file.modified().ok().map(to_parts).unwrap_or((0, 0));
    #[cfg(unix)]
    let (ctime_sec, ctime_nsec) = {
        use std::os::unix::fs::MetadataExt;
        (file.ctime() as u32, file.ctime_nsec() as u32)
    };
    #[cfg(not(unix))]
    let (ctime_sec, ctime_nsec) = file
        .created()
        .ok()
        .map(to_parts)
        .unwrap_or((mtime_sec, mtime_nsec));
    (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec)
}

impl IndexEntry {
    /// The entry with the record of `file`.
    pub fn recorded(self, file: &Metadata) -> Self {
        let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec) = file_times(file);
        #[cfg(unix)]
        let (dev, ino, uid, gid) = {
            use std::os::unix::fs::MetadataExt;
            (file.dev() as u32, file.ino() as u32, file.uid(), file.gid())
        };
        #[cfg(not(unix))]
        let (dev, ino, uid, gid) = (0, 0, 0, 0);
        Self {
            ctime_sec,
            ctime_nsec,
            mtime_sec,
            mtime_nsec,
            dev,
            ino,
            uid,
            gid,
            size: file.len().min(u64::from(u32::MAX)) as u32,
            ..self
        }
    }
}

/// The fields of an entry that tell whether its file was changed. Whatever compares an entry with
/// its file has to go by the same ones.
///
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corecheckStat>.
/// Measured with git 2.43.0 and 2.56.1: only whole seconds count, and the device does not. The
/// document says that `minimal` keeps the change time where `core.trustCtime` is set; both
/// versions do not compare it then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordFields {
    change_time: bool,
    place: bool,
}

impl RecordFields {
    /// By `core.trustCtime` and the value of `core.checkStat`.
    pub fn new(trust_ctime: bool, check_stat: Option<&str>) -> Self {
        let is_minimal = check_stat.is_some_and(|value| value.eq_ignore_ascii_case("minimal"));
        Self {
            change_time: !is_minimal && trust_ctime,
            place: !is_minimal,
        }
    }

    /// Whether `file` can be the one of `entry` by its size, times, number and owner.
    pub fn fit(self, entry: &IndexEntry, file: &Metadata) -> bool {
        let (_, _, seconds, _) = file_times(file);
        let size = file.len().min(u64::from(u32::MAX)) as u32;
        (entry.size, entry.mtime_sec) == (size, seconds)
            && !has_no_size(entry)
            && self.is_same_file(entry, file)
    }

    #[cfg(unix)]
    fn is_same_file(self, entry: &IndexEntry, file: &Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        let place = (file.ino() as u32, file.uid(), file.gid());
        (!self.change_time || entry.ctime_sec == file.ctime() as u32)
            && (!self.place || (entry.ino, entry.uid, entry.gid) == place)
    }

    /// Elsewhere the change time, the number and the owner are not compared. This was decided and
    /// not measured: a value that the system does not give must not count as a change.
    #[cfg(not(unix))]
    fn is_same_file(self, _: &IndexEntry, _: &Metadata) -> bool {
        true
    }
}

/// Whether the size 0 of `entry` is a mark that its file may have another content (see `young.rs`),
/// and not the size of a file: an emptied file must not fit it.
fn has_no_size(entry: &IndexEntry) -> bool {
    let empty = || arks_hash::hash_bytes(object_format(entry.oid.kind()), b"blob 0\0");
    entry.size == 0 && !empty().is_ok_and(|empty| entry.oid.as_bytes() == empty.as_bytes())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    /// The entry that fits `file` in all fields.
    fn entry(file: &Metadata) -> IndexEntry {
        let entry = IndexEntry {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode: 0o100_644,
            uid: 0,
            gid: 0,
            size: 0,
            oid: arks_oid::Oid::from_hex(&"1".repeat(40)).unwrap(),
            flags: 1,
            flags_extended: None,
            path: "f".into(),
        };
        entry.recorded(file)
    }

    /// What git 2.43.0 and 2.56.1 compare: one field of the entry has another value.
    #[test]
    fn the_fields_that_git_compares() {
        type Change = fn(&mut IndexEntry);
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("f"), "one\n").unwrap();
        let file = dir.path().join("f").symlink_metadata().unwrap();
        let settings = [
            (true, Some("default")),
            (false, Some("default")),
            (true, Some("minimal")),
            (false, Some("minimal")),
        ];
        let rows: [(&str, Change, [bool; 4]); 10] = [
            ("nothing", |_| (), [false; 4]),
            ("size", |e| e.size += 1, [true; 4]),
            ("mtime", |e| e.mtime_sec += 1, [true; 4]),
            ("mtime fraction", |e| e.mtime_nsec ^= 1, [false; 4]),
            ("ctime", |e| e.ctime_sec += 1, [true, false, false, false]),
            ("ctime fraction", |e| e.ctime_nsec ^= 1, [false; 4]),
            ("device", |e| e.dev ^= 1, [false; 4]),
            ("number", |e| e.ino ^= 1, [true, true, false, false]),
            ("user", |e| e.uid ^= 1, [true, true, false, false]),
            ("group", |e| e.gid ^= 1, [true, true, false, false]),
        ];
        for (name, change, is_compared) in rows {
            let mut other = entry(&file);
            change(&mut other);
            for ((trust_ctime, check_stat), is_compared) in settings.into_iter().zip(is_compared) {
                let fits = RecordFields::new(trust_ctime, check_stat).fit(&other, &file);
                assert_eq!(!fits, is_compared, "{name} {trust_ctime:?} {check_stat:?}");
            }
        }
        let by_default = RecordFields::new(true, Some("default"));
        assert_eq!(RecordFields::new(true, None), by_default);
    }

    /// The size 0 of an entry with content is a mark, and no emptied file is the one of it.
    #[test]
    fn an_empty_file_fits_only_the_empty_object() {
        const EMPTY: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("f"), "").unwrap();
        let file = dir.path().join("f").symlink_metadata().unwrap();
        let mut entry = entry(&file);
        for minimal in [None, Some("minimal")] {
            assert!(!RecordFields::new(true, minimal).fit(&entry, &file));
        }
        entry.oid = arks_oid::Oid::from_hex(EMPTY).unwrap();
        assert!(RecordFields::new(true, None).fit(&entry, &file));
    }
}
