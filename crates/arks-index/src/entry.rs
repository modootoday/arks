//! Cache entries and sort order.

use crate::error::IndexError;
use arks_oid::{Oid, OidKind};
use std::cmp::Ordering;

pub const CE_VALID: u16 = 0x8000;
pub const CE_EXTENDED: u16 = 0x4000;
pub const CE_STAGEMASK: u16 = 0x3000;
pub const CE_STAGE_SHIFT: u16 = 12;
pub const CE_NAMEMASK: u16 = 0x0fff;
/// Extended entry flag (`flags_extended` bit 14): skip-worktree (`gitformat-index`).
pub const CE_SKIP_WORKTREE: u16 = 0x4000;
/// Extended entry flag (`flags_extended` bit 13): intent-to-add (`gitformat-index`).
pub const CE_INTENT_TO_ADD: u16 = 0x2000;
/// Sparse-directory cache entry mode (`S_IFDIR`, `040000` octal per `gitformat-index`).
pub const MODE_SPARSE_DIR: u32 = 0o040000;

/// One index cache entry (`gitformat-index`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub ctime_sec: u32,
    pub ctime_nsec: u32,
    pub mtime_sec: u32,
    pub mtime_nsec: u32,
    pub dev: u32,
    pub ino: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u32,
    pub oid: Oid,
    pub flags: u16,
    pub flags_extended: Option<u16>,
    pub path: String,
}

impl IndexEntry {
    pub fn stage(&self) -> u16 {
        (self.flags & CE_STAGEMASK) >> CE_STAGE_SHIFT
    }

    /// Returns `true` when the extended `CE_SKIP_WORKTREE` bit is set.
    pub fn is_skip_worktree(&self) -> bool {
        self.flags_extended
            .is_some_and(|ext| ext & CE_SKIP_WORKTREE != 0)
    }

    /// Returns `true` when the `CE_VALID` ("assume unchanged") bit is set: the
    /// work tree file is taken to match the entry without looking at it.
    pub fn is_assume_unchanged(&self) -> bool {
        self.flags & CE_VALID != 0
    }

    /// Returns `true` when this entry represents a sparse-directory tree entry
    /// (`mode == MODE_SPARSE_DIR` and trailing `/`).
    pub fn is_sparse_dir(&self) -> bool {
        self.mode == MODE_SPARSE_DIR && self.path.ends_with('/')
    }

    /// Construct a stage-0 sparse-directory entry with zeroed stat fields,
    /// `CE_EXTENDED`, and `CE_SKIP_WORKTREE`.
    pub fn sparse_dir(dir_with_slash: String, tree_oid: Oid) -> Self {
        Self {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode: MODE_SPARSE_DIR,
            uid: 0,
            gid: 0,
            size: 0,
            oid: tree_oid,
            flags: CE_EXTENDED,
            flags_extended: Some(CE_SKIP_WORKTREE),
            path: dir_with_slash,
        }
    }
}

/// Validate `gitformat-index` invariants on a `MODE_SPARSE_DIR` entry.
pub(crate) fn validate_sparse_dir_entry(entry: &IndexEntry) -> Result<(), IndexError> {
    if entry.mode != MODE_SPARSE_DIR {
        return Ok(());
    }
    if !entry.path.ends_with('/') || entry.path == "/" {
        return Err(IndexError::Corrupt(format!(
            "sparse-directory entry {:?} must be a non-root path ending with '/'",
            entry.path
        )));
    }
    if entry.stage() != 0 {
        return Err(IndexError::Corrupt(format!(
            "sparse-directory entry {:?} must have stage 0, got {}",
            entry.path,
            entry.stage()
        )));
    }
    if !entry.is_skip_worktree() {
        return Err(IndexError::Corrupt(format!(
            "sparse-directory entry {:?} must carry CE_SKIP_WORKTREE",
            entry.path
        )));
    }
    Ok(())
}

/// Compare paths as unsigned bytes (`memcmp`), then stage.
pub fn cmp_entries(a: &IndexEntry, b: &IndexEntry) -> Ordering {
    let path_ord = a.path.as_bytes().cmp(b.path.as_bytes());
    if path_ord != Ordering::Equal {
        return path_ord;
    }
    a.stage().cmp(&b.stage())
}

pub fn entries_sorted(entries: &[IndexEntry]) -> bool {
    entries
        .windows(2)
        .all(|w| cmp_entries(&w[0], &w[1]) != Ordering::Greater)
}

/// What `fsck` says of entries that do not stand in the order of their names and stages, or of
/// a second entry for a file that is merged.
pub fn wrong_order(entries: &[IndexEntry]) -> Option<String> {
    entries.windows(2).find_map(|pair| {
        let (first, second) = (&pair[0], &pair[1]);
        let name = &first.path;
        match name.as_bytes().cmp(second.path.as_bytes()) {
            Ordering::Less => None,
            Ordering::Greater => Some("unordered stage entries in index".into()),
            Ordering::Equal if first.stage() == 0 => {
                Some(format!("multiple stage entries for merged file '{name}'"))
            }
            Ordering::Equal => (first.stage() > second.stage())
                .then(|| format!("unordered stage entries for '{name}'")),
        }
    })
}

/// The extended flags of an entry. gitformat-index: the first bit is reserved, and all bits behind
/// skip-worktree and intent-to-add must be zero.
pub(crate) fn extended_flags(bytes: [u8; 2]) -> Result<u16, IndexError> {
    let flags = u16::from_be_bytes(bytes);
    match flags & !(CE_SKIP_WORKTREE | CE_INTENT_TO_ADD) {
        0 => Ok(flags),
        _ => Err(IndexError::UnknownEntryFormat(u32::from(flags) << 16)),
    }
}

/// The fields of an entry before its name, and where the name begins.
fn read_fields(
    data: &[u8],
    offset: usize,
    version: u32,
    hash_kind: OidKind,
) -> Result<(IndexEntry, usize), IndexError> {
    let oid_len = hash_kind.digest_len();
    let fixed = data.get(offset..).and_then(|d| d.get(..40 + oid_len + 2));
    let fixed = fixed.ok_or(IndexError::Truncated)?;
    let number = |field: usize| {
        let at = 4 * field;
        u32::from_be_bytes([fixed[at], fixed[at + 1], fixed[at + 2], fixed[at + 3]])
    };
    let oid = Oid::from_bytes(hash_kind, &fixed[40..40 + oid_len])
        .map_err(|e| IndexError::Corrupt(format!("oid: {e}")))?;
    let flags = u16::from_be_bytes([fixed[40 + oid_len], fixed[41 + oid_len]]);
    let mut name_at = offset + fixed.len();
    let mut flags_extended = None;
    if flags & CE_EXTENDED != 0 {
        if version < 3 {
            return Err(IndexError::Corrupt(
                "extended flags in index version < 3".into(),
            ));
        }
        let more = data.get(name_at..name_at + 2);
        let more = more.ok_or(IndexError::Truncated)?;
        flags_extended = Some(extended_flags([more[0], more[1]])?);
        name_at += 2;
    }
    let entry = IndexEntry {
        ctime_sec: number(0),
        ctime_nsec: number(1),
        mtime_sec: number(2),
        mtime_nsec: number(3),
        dev: number(4),
        ino: number(5),
        mode: number(6),
        uid: number(7),
        gid: number(8),
        size: number(9),
        oid,
        flags,
        flags_extended,
        path: String::new(),
    };
    Ok((entry, name_at))
}

pub(crate) fn read_entry_v2_v3(
    data: &[u8],
    offset: usize,
    version: u32,
    hash_kind: OidKind,
) -> Result<(IndexEntry, usize), IndexError> {
    let (mut entry, name_at) = read_fields(data, offset, version, hash_kind)?;
    let name_len = usize::from(entry.flags & CE_NAMEMASK);
    entry.path = if name_len < usize::from(CE_NAMEMASK) {
        let name = data.get(name_at..name_at + name_len);
        let name = name.ok_or(IndexError::Truncated)?;
        if data.get(name_at + name_len).is_some_and(|b| *b != 0) {
            return Err(IndexError::Corrupt("missing path NUL".into()));
        }
        if name.contains(&0) {
            return Err(IndexError::PathNul);
        }
        path(name.to_vec())?
    } else {
        // gitformat-index: name_len == 0x0fff signals path >= 4095 bytes; scan to NUL.
        path(until_nul(data, name_at)?.to_vec())?
    };
    // One to eight NUL bytes bring the entry to a multiple of eight. A file
    // that ends before them has lost nothing of the entry.
    let len = (name_at + entry.path.len() + 1 - offset).next_multiple_of(8);
    Ok((entry, offset + len))
}

fn path(name: Vec<u8>) -> Result<String, IndexError> {
    String::from_utf8(name).map_err(|_| IndexError::NameNotUtf8)
}

fn until_nul(data: &[u8], start: usize) -> Result<&[u8], IndexError> {
    let rest = data.get(start..).unwrap_or_default();
    let nul = rest.iter().position(|b| *b == 0);
    Ok(&rest[..nul.ok_or(IndexError::Truncated)?])
}

pub(crate) fn read_entry_v4(
    data: &[u8],
    offset: usize,
    prev_path: &str,
    hash_kind: OidKind,
) -> Result<(IndexEntry, usize), IndexError> {
    let (mut entry, name_at) = read_fields(data, offset, 4, hash_kind)?;
    // gitformat-index v4: offset varint `strip`, then the NUL-terminated
    // suffix; entries are not padded. A name can end inside of a character
    // that the next name shares, so names are put together as bytes.
    let (strip, suffix_at) = read_varint(data, name_at)?;
    let suffix = until_nul(data, suffix_at)?;
    let kept = prev_path
        .len()
        .checked_sub(strip)
        .ok_or_else(|| IndexError::Corrupt("v4 path strip exceeds previous path".into()))?;
    entry.path = path([&prev_path.as_bytes()[..kept], suffix].concat())?;
    Ok((entry, suffix_at + suffix.len() + 1))
}

fn read_varint(data: &[u8], mut offset: usize) -> Result<(usize, usize), IndexError> {
    let mut value = 0usize;
    let start = offset;
    loop {
        if offset >= data.len() {
            return Err(IndexError::Truncated);
        }
        let b = data[offset];
        offset += 1;
        // Offset encoding (git varint.c): each continuation adds one.
        if offset - start > 1 {
            value += 1;
        }
        if value > usize::MAX >> 7 {
            return Err(IndexError::Corrupt("varint too long".into()));
        }
        value = (value << 7) | (b & 0x7f) as usize;
        if b & 0x80 == 0 {
            break;
        }
    }
    Ok((value, offset))
}

pub(crate) fn write_entry_v2(
    buf: &mut Vec<u8>,
    entry: &IndexEntry,
    hash_kind: OidKind,
    write_version: u32,
    prev_path: &str,
) -> Result<(), IndexError> {
    if entry.path.as_bytes().contains(&0) {
        return Err(IndexError::PathNul);
    }
    let path_bytes = entry.path.as_bytes();
    let need_extended = entry.flags_extended.is_some() || path_bytes.len() >= CE_NAMEMASK as usize;
    let entry_start = buf.len();
    let mut flags = entry.flags & !(CE_NAMEMASK);
    flags &= !CE_EXTENDED;
    let name_len = path_bytes.len().min(CE_NAMEMASK as usize) as u16;
    if need_extended {
        if write_version < 3 {
            return Err(IndexError::Corrupt(
                "extended entry flags require index version >= 3".into(),
            ));
        }
        flags |= CE_EXTENDED | name_len;
    } else {
        flags |= name_len;
    }
    buf.extend_from_slice(&entry.ctime_sec.to_be_bytes());
    buf.extend_from_slice(&entry.ctime_nsec.to_be_bytes());
    buf.extend_from_slice(&entry.mtime_sec.to_be_bytes());
    buf.extend_from_slice(&entry.mtime_nsec.to_be_bytes());
    buf.extend_from_slice(&entry.dev.to_be_bytes());
    buf.extend_from_slice(&entry.ino.to_be_bytes());
    buf.extend_from_slice(&entry.mode.to_be_bytes());
    buf.extend_from_slice(&entry.uid.to_be_bytes());
    buf.extend_from_slice(&entry.gid.to_be_bytes());
    buf.extend_from_slice(&entry.size.to_be_bytes());
    buf.extend_from_slice(entry.oid.as_bytes());
    buf.extend_from_slice(&flags.to_be_bytes());
    if need_extended {
        let ext = entry.flags_extended.unwrap_or(0);
        buf.extend_from_slice(&ext.to_be_bytes());
    }
    if write_version >= 4 {
        // Prefix-compressed path: strip count (offset varint) + suffix + NUL.
        let prev = prev_path.as_bytes();
        let common = prev
            .iter()
            .zip(path_bytes)
            .take_while(|(a, b)| a == b)
            .count();
        write_varint(buf, (prev.len() - common) as u64);
        buf.extend_from_slice(&path_bytes[common..]);
        buf.push(0);
        let _ = hash_kind;
        return Ok(());
    }
    buf.extend_from_slice(path_bytes);
    buf.push(0);
    let consumed = buf.len() - entry_start;
    let pad = (8 - (consumed % 8)) % 8;
    buf.extend(std::iter::repeat_n(0u8, pad));
    let _ = hash_kind;
    Ok(())
}

/// git offset varint (`encode_varint`).
fn write_varint(buf: &mut Vec<u8>, mut value: u64) {
    let mut tmp = [0u8; 16];
    let mut pos = tmp.len() - 1;
    tmp[pos] = (value & 127) as u8;
    value >>= 7;
    while value != 0 {
        value -= 1;
        pos -= 1;
        tmp[pos] = 128 | (value & 127) as u8;
        value >>= 7;
    }
    buf.extend_from_slice(&tmp[pos..]);
}
