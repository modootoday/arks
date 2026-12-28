//! Entries that an index file has with the size 0 ("racily clean", see
//! `young.rs`). Every write asks for them and nearly no index has one, so the
//! file is walked over, and only such an entry is read.
//! Format: <https://git-scm.com/docs/index-format>.

use crate::checksum::object_format;
use crate::cmp_entries;
use crate::entry::{CE_EXTENDED, CE_NAMEMASK, IndexEntry, read_entry_v2_v3};
use crate::header::{parse_header, validate_version};
use crate::index::Index;
use crate::young::{MODE_GITLINK, same_but_size};
use arks_oid::OidKind;
use std::fs;
use std::io::Read;
use std::path::Path;

/// Where the object begins: after times, `dev`, `ino`, mode, `uid`, `gid` and size.
const OBJECT: usize = 40;

impl Index {
    /// Positions of the entries that differ from their entry in the file at
    /// `path` only by the size 0 there.
    pub(crate) fn marked_in(&self, path: &Path, hash_kind: OidKind) -> Vec<usize> {
        let walked = fs::File::open(path)
            .ok()
            .and_then(|file| marks(file, hash_kind));
        let marks = match walked {
            Some(marks) => marks,
            None => Self::read_path(path, hash_kind).map_or_else(|_| Vec::new(), |i| i.entries),
        };
        let position = |o: &IndexEntry| {
            let i = self.entries.binary_search_by(|e| cmp_entries(e, o)).ok()?;
            same_but_size(&self.entries[i], o).then_some(i)
        };
        let marks = marks.iter().filter(|o| o.size == 0);
        marks.filter_map(position).collect()
    }
}

/// The entries with the size 0, a time, and an object that is not the empty
/// blob. `None` when the walk cannot say it and the file has to be parsed.
fn marks(mut file: impl Read, hash_kind: OidKind) -> Option<Vec<IndexEntry>> {
    let mut header = [0; 12];
    file.read_exact(&mut header).ok()?;
    let (version, mut left, _) = parse_header(&header).ok()?;
    let empty = arks_hash::hash_bytes(object_format(hash_kind), b"blob 0\0").ok()?;
    let mut found = Vec::new();
    let mut part = vec![0; 1 << 16];
    let (mut at, mut end) = (0, 0);
    while left > 0 {
        let rest = &part[at..end];
        if let Some(len) = entry_len(rest, version, empty.as_bytes().len())? {
            if is_mark(rest, empty.as_bytes()) {
                // In version 4 the name needs the names before it.
                if version == 4 {
                    return None;
                }
                found.push(read_entry_v2_v3(rest, 0, version, hash_kind).ok()?.0);
            }
            at += len;
            left -= 1;
            continue;
        }
        // The rest of the entry is still in the file.
        part.copy_within(at..end, 0);
        (at, end) = (0, end - at);
        if end == part.len() {
            part.resize(2 * end, 0);
        }
        match file.read(&mut part[end..]).ok()? {
            0 => return None,
            n => end += n,
        }
    }
    Some(found)
}

/// Whether an index has a sound header and entries that do not fit into the file: it was cut, or
/// the number of entries is too high. For git the entries behind that are empty ones, which a
/// command that puts a whole tree in the place of the index drops.
pub fn has_cut_entries(index: &[u8], hash_kind: OidKind) -> bool {
    let oid_len = hash_kind.digest_len();
    let Ok((version, count, mut at)) = parse_header(index) else {
        return false;
    };
    if validate_version(version).is_err() || index.len() < at + oid_len {
        return false;
    }
    for _ in 0..count {
        match entry_len(&index[at..], version, oid_len) {
            Some(Some(len)) => at += len,
            _ => return true,
        }
    }
    false
}

/// The length of the entry at the start of `data`: `Some(None)` when there is
/// not all of it, `None` when its name does not end where the flags say.
fn entry_len(data: &[u8], version: u32, oid_len: usize) -> Option<Option<usize>> {
    let flags_at = OBJECT + oid_len;
    let Some(&[high, low]) = data.get(flags_at..flags_at + 2) else {
        return Some(None);
    };
    let flags = u16::from_be_bytes([high, low]);
    let mut name_at = flags_at + 2;
    if flags & CE_EXTENDED != 0 {
        name_at += 2;
    }
    let nul_from = |at: usize| Some(at + data.get(at..)?.iter().position(|&b| b == 0)?);
    if version == 4 {
        // First how much goes from the name before; its last byte has no high bit.
        let count = data.get(name_at..).unwrap_or_default();
        let count = count.iter().position(|b| b & 0x80 == 0);
        return Some(count.and_then(|n| Some(nul_from(name_at + n + 1)? + 1)));
    }
    let nul = match flags & CE_NAMEMASK {
        // The flags have no room for the length of a longer name.
        CE_NAMEMASK => nul_from(name_at),
        short => Some(name_at + usize::from(short)),
    };
    let Some(nul) = nul else {
        return Some(None);
    };
    // One to eight NUL bytes bring the entry to a multiple of eight.
    let len = (nul + 1).next_multiple_of(8);
    if data.len() < len {
        return Some(None);
    }
    (data[nul] == 0).then_some(Some(len))
}

/// A submodule has the size 0 always, an entry without a time was never compared.
fn is_mark(entry: &[u8], empty: &[u8]) -> bool {
    let is_zero = |field: usize| entry[field..field + 4] == [0; 4];
    is_zero(36)
        && !is_zero(8)
        && entry[24..28] != MODE_GITLINK.to_be_bytes()
        && entry[OBJECT..OBJECT + empty.len()] != *empty
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_oid::Oid;

    const KINDS: [OidKind; 2] = [OidKind::Sha1, OidKind::Sha256];

    /// Gives its bytes in small pieces.
    struct Slow<'a>(&'a [u8]);

    impl Read for Slow<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(7);
            self.0.read(&mut buf[..n])
        }
    }

    fn oid(digit: &str, kind: OidKind) -> Oid {
        Oid::from_hex(&digit.repeat(2 * kind.digest_len())).unwrap()
    }

    fn entry(path: &str, oid: Oid, version: u32) -> IndexEntry {
        IndexEntry {
            ctime_sec: 1,
            ctime_nsec: 2,
            mtime_sec: 3,
            mtime_nsec: 4,
            dev: 5,
            ino: 6,
            mode: 0o100_644,
            uid: 7,
            gid: 8,
            size: 9,
            oid,
            flags: 0,
            // As with `add -N`: the flags are two bytes longer.
            flags_extended: (version == 3).then_some(0x2000),
            path: path.into(),
        }
    }

    fn index(version: u32, entries: Vec<IndexEntry>) -> Index {
        Index {
            version,
            entries,
            extensions: Vec::new(),
        }
    }

    /// `a`, `name` and `z` in memory; the last two have the size 0 in the file
    /// and are changed there. The positions found, in each version and with
    /// each kind of object.
    fn found(name: &str, change: fn(&mut IndexEntry)) -> Vec<Vec<usize>> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index");
        let mut all = Vec::new();
        for kind in KINDS {
            for version in [2, 3, 4] {
                let names = ["a", name, "z"];
                let memory = index(
                    version,
                    names.map(|n| entry(n, oid("1", kind), version)).into(),
                );
                let mut file = memory.clone();
                for e in &mut file.entries[1..] {
                    e.size = 0;
                    change(e);
                }
                let bytes = file.write(kind).unwrap();
                let walked = marks(&bytes[..], kind);
                assert_eq!(marks(Slow(&bytes), kind), walked);
                assert_eq!(marks(&bytes[..bytes.len() / 2], kind), None);
                fs::write(&path, bytes).unwrap();
                all.push(memory.marked_in(&path, kind));
            }
        }
        all
    }

    #[test]
    fn an_entry_that_differs_by_the_size_0_is_found() {
        // Around a multiple of eight, around what the flags hold, and more than one part.
        for n in [1, 2, 3, 4, 5, 6, 7, 8, 9, 4094, 4095, 4096, 70_000] {
            assert_eq!(found(&"n".repeat(n), |_| ()), vec![vec![1, 2]; 6]);
        }
    }

    #[test]
    fn any_other_entry_is_not() {
        let other: &[fn(&mut IndexEntry)] = &[
            |e| e.size = 9,
            |e| e.size = 10,
            |e| e.ctime_sec += 1,
            |e| e.ctime_nsec += 1,
            |e| e.mtime_sec += 1,
            |e| e.mtime_sec = 0,
            |e| e.mtime_nsec += 1,
            |e| e.dev += 1,
            |e| e.ino += 1,
            |e| e.uid += 1,
            |e| e.gid += 1,
            |e| e.flags |= 0x1000,
            |e| e.oid = oid("2", e.oid.kind()),
        ];
        for change in other {
            assert_eq!(found("name", *change), vec![Vec::<usize>::new(); 6]);
        }
    }

    /// The walk gives up on a marked entry in version 4 and on a wrong length,
    /// and does not say that there is none.
    #[test]
    fn what_the_walk_cannot_say_is_not_none() {
        for kind in KINDS {
            let mut e = entry("name", oid("1", kind), 2);
            e.size = 0;
            let bytes = index(4, vec![e.clone()]).write(kind).unwrap();
            assert_eq!(marks(&bytes[..], kind), None);
            let mut bytes = index(2, vec![e.clone(), entry("z", e.oid, 2)])
                .write(kind)
                .unwrap();
            assert_eq!(marks(&bytes[..], kind).unwrap().len(), 1);
            bytes[12 + OBJECT + kind.digest_len() + 1] = 3;
            assert_eq!(marks(&bytes[..], kind), None);
        }
    }

    /// A file that was empty and is edited has the size 0 in both, and a
    /// submodule has it always: they are walked over.
    #[test]
    fn an_empty_file_and_a_submodule_are_no_marks() {
        let empty = [
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
            "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
        ];
        for (kind, hex) in KINDS.into_iter().zip(empty) {
            for version in [2, 3, 4] {
                let mut file = entry("a", Oid::from_hex(hex).unwrap(), version);
                let mut submodule = entry("s", oid("1", kind), version);
                (file.size, submodule.size) = (0, 0);
                submodule.mode = MODE_GITLINK;
                let bytes = index(version, vec![file, submodule]).write(kind).unwrap();
                assert_eq!(marks(&bytes[..], kind), Some(Vec::new()));
            }
        }
    }
}
