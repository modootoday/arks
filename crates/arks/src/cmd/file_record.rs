//! Whether the file of an index entry was changed, by what the index knows of it.

use super::config::bool_value;
use super::shared::{file_times, index_file_mtime};
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_index::IndexEntry;
use arks_repo::Repository;
use std::fs;

/// What the index says of its files without a look at their contents.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FileRecords {
    fields: Fields,
    index_seconds: u32,
}

impl FileRecords {
    /// To be asked for before the index is read.
    pub(crate) fn load(repo: &Repository) -> CliResult<Self> {
        Ok(Self {
            fields: Fields::load(repo)?,
            index_seconds: index_file_mtime(repo).map_or(0, |(seconds, _)| seconds),
        })
    }

    /// Whether `file` is the unchanged file of `entry`. One from the second in which the index
    /// was written can have an edit that does not show: its content has to be compared.
    /// Cite: <https://git-scm.com/docs/racy-git>
    pub(crate) fn hold(&self, entry: &IndexEntry, file: &fs::Metadata) -> bool {
        self.is_older(entry) && self.fit(entry, file)
    }

    /// The same for a file whose content has been compared.
    pub(crate) fn fit(&self, entry: &IndexEntry, file: &fs::Metadata) -> bool {
        self.fields.fit(entry, file)
    }

    /// Whether the file of `entry` was recorded before the second in which the index was written.
    pub(crate) fn is_older(&self, entry: &IndexEntry) -> bool {
        entry.mtime_sec < self.index_seconds
    }

    /// `entry` with the record of `file`.
    pub(crate) fn renew(entry: IndexEntry, file: &fs::Metadata) -> IndexEntry {
        let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec) = file_times(file);
        #[cfg(unix)]
        let (dev, ino, uid, gid) = {
            use std::os::unix::fs::MetadataExt;
            (file.dev() as u32, file.ino() as u32, file.uid(), file.gid())
        };
        #[cfg(not(unix))]
        let (dev, ino, uid, gid) = (0, 0, 0, 0);
        IndexEntry {
            ctime_sec,
            ctime_nsec,
            mtime_sec,
            mtime_nsec,
            dev,
            ino,
            uid,
            gid,
            size: file.len().min(u64::from(u32::MAX)) as u32,
            ..entry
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
struct Fields {
    change_time: bool,
    place: bool,
}

impl Fields {
    /// By `core.trustCtime` and the value of `core.checkStat`.
    fn new(trust_ctime: bool, check_stat: Option<&str>) -> Self {
        let is_minimal = check_stat.is_some_and(|value| value.eq_ignore_ascii_case("minimal"));
        Self {
            change_time: !is_minimal && trust_ctime,
            place: !is_minimal,
        }
    }

    fn load(repo: &Repository) -> CliResult<Self> {
        let config = ConfigSet::load(Some(repo.git_dir()));
        let key = "core.trustctime";
        let trust_ctime = match config.get(key) {
            Some(value) => bool_value(Some(&value)).ok_or_else(|| {
                CliError::fatal(format!("bad boolean config value '{value}' for '{key}'"))
            })?,
            None => true,
        };
        Ok(Self::new(
            trust_ctime,
            config.get("core.checkstat").as_deref(),
        ))
    }

    /// Whether `file` can be the one of `entry` by its size, times, number and owner.
    fn fit(self, entry: &IndexEntry, file: &fs::Metadata) -> bool {
        let (_, _, seconds, _) = file_times(file);
        let size = file.len().min(u64::from(u32::MAX)) as u32;
        (entry.size, entry.mtime_sec) == (size, seconds) && self.is_same_file(entry, file)
    }

    #[cfg(unix)]
    fn is_same_file(self, entry: &IndexEntry, file: &fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        let place = (file.ino() as u32, file.uid(), file.gid());
        (!self.change_time || entry.ctime_sec == file.ctime() as u32)
            && (!self.place || (entry.ino, entry.uid, entry.gid) == place)
    }

    /// Elsewhere the change time, the number and the owner are not compared. This was decided and
    /// not measured: a value that the system does not give must not count as a change.
    #[cfg(not(unix))]
    fn is_same_file(self, _: &IndexEntry, _: &fs::Metadata) -> bool {
        true
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The entry that fits `file` in all fields.
    fn entry(file: &fs::Metadata) -> IndexEntry {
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
        FileRecords::renew(entry, file)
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
                let fits = Fields::new(trust_ctime, check_stat).fit(&other, &file);
                assert_eq!(!fits, is_compared, "{name} {trust_ctime:?} {check_stat:?}");
            }
        }
        let by_default = Fields::new(true, Some("default"));
        assert_eq!(Fields::new(true, None), by_default);
    }
}
