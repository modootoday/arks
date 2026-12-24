//! Checks the packs before anything is deleted.
//!
//! Git does not use a pack whose `.pack` and `.idx` do not belong together: an
//! object that is only there counts as missing. The object store of arks reads
//! such a pack, so the commands that delete have to ask here.
//!
//! Cite: <https://git-scm.com/docs/gitformat-pack>.

use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_pack::PackIndexView;
use arks_repo::Repository;
use arks_store::pack_files::Flush;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufRead, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const V2: [u8; 8] = [0xff, b't', b'O', b'c', 0, 0, 0, 2];
const FANOUT_LEN: usize = 256 * 4;

/// How often the packs are listed again because one went away meanwhile.
const AGAIN: usize = 5;

/// A pack that can be used.
pub(crate) struct Pack {
    /// Its path without extension.
    pub(crate) base: PathBuf,
    /// Its `.idx` as it was read.
    pub(crate) idx: Vec<u8>,
}

/// The packs of a repository as Git sees them, at one moment.
#[derive(Default)]
pub(crate) struct Packs {
    pub(crate) usable: Vec<Pack>,
    /// Packs with an `.idx` that cannot be used, by their path without extension.
    pub(crate) without_index: Vec<PathBuf>,
    /// Objects that are named by a pack and cannot be had from any place.
    lost: HashSet<Oid>,
    /// With an `.idx` that cannot be read, its objects are not known by name:
    /// then these are the packed objects that are there.
    only: Option<HashSet<Oid>>,
}

impl Packs {
    /// When a pack goes away while it is read, another program has put its
    /// objects into a new one. The list is then made again from the start.
    pub(crate) fn open(repo: &Repository) -> CliResult<Self> {
        let mut left = AGAIN;
        loop {
            match Self::list(repo)? {
                Ok(packs) => return Ok(packs),
                Err(gone) if left == 0 => return Err(gone),
                Err(_) => left -= 1,
            }
        }
    }

    /// The inner error: this pack went away meanwhile.
    ///
    /// An `.idx` without its `.pack` names objects that are not there; it is
    /// left out.
    fn list(repo: &Repository) -> CliResult<Result<Self, CliError>> {
        let mut packs = Self::default();
        let mut unusable = Vec::new();
        let files = idx_files(repo)?;
        super::moment::reached("packs listed");
        for idx in files {
            let pack = idx.with_extension("pack");
            let bytes = match fs::read(&idx) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Err(refusal(&idx, e))),
                Err(e) => return Err(refusal(&idx, e)),
            };
            if !pack.exists() {
                if idx.exists() {
                    continue;
                }
                return Ok(Err(refusal(&pack, io::Error::from(ErrorKind::NotFound))));
            }
            let hash_len = repo.object_format().digest_len();
            let Some(table) = Table::new(&bytes, hash_len) else {
                eprintln!("error: index file {} is corrupt", idx.display());
                packs.without_index.push(idx.with_extension(""));
                continue;
            };
            let names = || (0..table.count).filter_map(|n| table.name(repo, n));
            if let Err(e) = fits(&pack, &table) {
                if e.kind() == ErrorKind::NotFound {
                    return Ok(Err(refusal(&pack, e)));
                }
                eprintln!("error: packfile {}: {e}", pack.display());
                unusable.extend(names());
                continue;
            }
            let (body, sum) = bytes.split_at(bytes.len() - hash_len);
            if arks_hash::hash_container_bytes(repo.object_format(), body).as_bytes() != sum {
                // Git does not look at this checksum. Something in the file is
                // wrong, so look which objects still come out.
                packs.lost.extend(names().filter(|o| !is_sound(repo, o)));
            }
            let base = idx.with_extension("");
            packs.usable.push(Pack { base, idx: bytes });
        }
        if !unusable.is_empty() {
            let elsewhere = packs.names(repo);
            packs.lost.extend(
                unusable
                    .into_iter()
                    .filter(|o| !elsewhere.contains(o) && !loose(repo, o)),
            );
        }
        // The objects of alternates are not listed here.
        if !packs.without_index.is_empty()
            && !repo.store().objects_dir().join("info/alternates").exists()
        {
            packs.only = Some(packs.names(repo));
        }
        Ok(Ok(packs))
    }

    /// Whether an object is missing for Git, even if the store finds it.
    pub(crate) fn is_lost(&self, repo: &Repository, oid: &Oid) -> bool {
        let elsewhere = |only: &HashSet<Oid>| only.contains(oid) || loose(repo, oid);
        self.lost.contains(oid) || self.only.as_ref().is_some_and(|only| !elsewhere(only))
    }

    /// Every object the usable packs name.
    pub(crate) fn names(&self, repo: &Repository) -> HashSet<Oid> {
        let hash_len = repo.object_format().digest_len();
        let mut out = HashSet::new();
        for pack in &self.usable {
            if let Some(table) = Table::new(&pack.idx, hash_len) {
                out.extend((0..table.count).filter_map(|n| table.name(repo, n)));
            }
        }
        out
    }
}

fn idx_files(repo: &Repository) -> CliResult<Vec<PathBuf>> {
    let dir = repo.store().objects_dir().join("pack");
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(refusal(&dir, e)),
    };
    let mut out = Vec::new();
    for entry in rd {
        let path = entry.map_err(|e| refusal(&dir, e))?.path();
        if path.extension().is_some_and(|x| x == "idx") {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

fn refusal(path: &Path, why: impl std::fmt::Display) -> CliError {
    CliError::fatal(format!("cannot use '{}': {why}", path.display()))
}

fn loose(repo: &Repository, oid: &Oid) -> bool {
    let path = arks_object::loose_rel_path(oid);
    repo.store().objects_dir().join(path).is_file()
}

/// Whether the content that comes out under this name has this name.
pub(crate) fn is_sound(repo: &Repository, oid: &Oid) -> bool {
    let named = |kind, payload: &[u8]| {
        arks_hash::hash_object(repo.object_format(), kind, payload)
            .is_ok_and(|sum| sum.as_bytes() == oid.as_bytes())
    };
    let store = repo.store();
    store
        .visit_object(oid, |kind, payload| named(kind.as_str(), payload))
        .unwrap_or(false)
}

/// What Git compares when it opens a pack: header, object count, checksum.
fn fits(pack: &Path, table: &Table<'_>) -> io::Result<()> {
    let mut pack = File::open(pack)?;
    let mut head = [0; 12];
    pack.read_exact(&mut head)?;
    if &head[..4] != b"PACK" {
        return Err(bad("it is not a pack"));
    }
    if head[8..] != table.idx[table.names_at - 4..table.names_at] {
        return Err(bad("it does not have the objects its .idx names"));
    }
    let mut checksum = vec![0; table.hash_len];
    pack.seek(SeekFrom::End(-(table.hash_len as i64)))?;
    pack.read_exact(&mut checksum)?;
    let end = table.idx.len() - table.hash_len;
    if checksum != table.idx[end - table.hash_len..end] {
        return Err(bad("its checksum is not the one in its .idx"));
    }
    Ok(())
}

/// Whether the bytes of every object in the pack `base` have the checksum its
/// `.idx` gives. Asked before a pack is deleted: `repack` copies objects
/// without unpacking them, and would replace the only trace of a damaged one.
///
/// `None`: the pack is no longer there.
pub(crate) fn is_intact(
    repo: &Repository,
    base: &Path,
    view: &PackIndexView,
) -> CliResult<Option<bool>> {
    let Some(table) = Table::new(view.as_bytes(), repo.object_format().digest_len()) else {
        return Ok(Some(false));
    };
    let pack = base.with_extension("pack");
    match contents(&pack, &table) {
        Ok(intact) => Ok(Some(intact)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(refusal(&pack, e)),
    }
}

/// Whether the files of the pack `base` are in place, belong together and hold
/// `count` objects.
pub(crate) fn is_complete(repo: &Repository, base: &Path, count: usize) -> io::Result<bool> {
    let bytes = fs::read(base.with_extension("idx"))?;
    let Some(table) = Table::new(&bytes, repo.object_format().digest_len()) else {
        return Ok(false);
    };
    fits(&base.with_extension("pack"), &table)?;
    Ok(table.count == count)
}

fn contents(pack: &Path, table: &Table<'_>) -> io::Result<bool> {
    let entries: Option<Vec<(u64, u32)>> = (0..table.count)
        .map(|n| Some((table.offset(n)?, table.crc(n)?)))
        .collect();
    let Some(mut entries) = entries else {
        return Ok(false);
    };
    entries.sort_unstable();

    let file = File::open(pack)?;
    let end = file.metadata()?.len().saturating_sub(table.hash_len as u64);
    let mut file = io::BufReader::with_capacity(1 << 20, file);
    file.seek(SeekFrom::Start(12))?;
    let mut at = 12;
    for (n, (offset, crc)) in entries.iter().enumerate() {
        let next = entries.get(n + 1).map_or(end, |e| e.0);
        if *offset != at || next <= at || next > end {
            return Ok(false);
        }
        let mut sum = !0;
        let mut left = next - at;
        while left > 0 {
            let bytes = file.fill_buf()?;
            let part = bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            if part == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            sum = crc32(sum, &bytes[..part]);
            file.consume(part);
            left -= part as u64;
        }
        if !sum != *crc {
            return Ok(false);
        }
        at = next;
    }
    Ok(true)
}

/// Tables of the CRC-32 of zlib; number `n` moves a byte `n` places further.
const CRC_TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0; 256]; 8];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 1 == 0 {
                c >> 1
            } else {
                0xedb8_8320 ^ (c >> 1)
            };
            bit += 1;
        }
        tables[0][n] = c;
        n += 1;
    }
    let mut place = 1;
    while place < 8 {
        let mut n = 0;
        while n < 256 {
            let c = tables[place - 1][n];
            tables[place][n] = (c >> 8) ^ tables[0][(c & 0xff) as usize];
            n += 1;
        }
        place += 1;
    }
    tables
};

/// Continue the checksum `sum`, which starts and ends inverted.
fn crc32(mut sum: u32, bytes: &[u8]) -> u32 {
    let (chunks, rest) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let start = sum.to_le_bytes();
        sum = (0..8).fold(0, |out, i| {
            let byte = chunk[i] ^ start.get(i).copied().unwrap_or(0);
            out ^ CRC_TABLES[7 - i][usize::from(byte)]
        });
    }
    for byte in rest {
        sum = CRC_TABLES[0][usize::from(sum.to_le_bytes()[0] ^ byte)] ^ (sum >> 8);
    }
    sum
}

fn bad(why: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, why)
}

/// The tables of an `.idx`. Version 2 has a column each for names, checksums
/// and offsets; version 1 has rows of offset and name.
struct Table<'a> {
    idx: &'a [u8],
    hash_len: usize,
    count: usize,
    names_at: usize,
    v2: bool,
}

impl<'a> Table<'a> {
    fn new(idx: &'a [u8], hash_len: usize) -> Option<Self> {
        let v2 = idx.starts_with(&V2);
        let names_at = if v2 {
            V2.len() + FANOUT_LEN
        } else {
            FANOUT_LEN
        };
        let (fanout, _) = idx.get(names_at - FANOUT_LEN..names_at)?.as_chunks::<4>();
        if !fanout.is_sorted() {
            return None;
        }
        let count = usize::try_from(u32::from_be_bytes(*fanout.last()?)).ok()?;
        let row = hash_len + if v2 { 8 } else { 4 };
        let least = names_at
            .checked_add(count.checked_mul(row)?)?
            .checked_add(2 * hash_len)?;
        let fits = if v2 {
            idx.len() >= least
        } else {
            idx.len() == least
        };
        fits.then_some(Self {
            idx,
            hash_len,
            count,
            names_at,
            v2,
        })
    }

    fn name(&self, repo: &Repository, n: usize) -> Option<Oid> {
        let at = if self.v2 {
            self.names_at + n * self.hash_len
        } else {
            self.names_at + n * (4 + self.hash_len) + 4
        };
        Oid::from_bytes(repo.oid_kind(), self.idx.get(at..at + self.hash_len)?).ok()
    }

    fn word(&self, at: usize) -> Option<u32> {
        let word = self.idx.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes(word.try_into().ok()?))
    }

    /// Version 1 has no checksums.
    fn crc(&self, n: usize) -> Option<u32> {
        let at = self.names_at + self.count * self.hash_len + n * 4;
        self.v2.then(|| self.word(at))?
    }

    fn offset(&self, n: usize) -> Option<u64> {
        if !self.v2 {
            let at = self.names_at + n * (4 + self.hash_len);
            return self.word(at).map(u64::from);
        }
        let offsets_at = self.names_at + self.count * (self.hash_len + 4);
        let word = self.word(offsets_at + n * 4)?;
        if word >> 31 == 0 {
            return Some(word.into());
        }
        // The other bits are a place in the table of 64-bit offsets.
        let at = usize::try_from(word & 0x7fff_ffff).ok()?.checked_mul(8)?;
        let at = at.checked_add(offsets_at + self.count * 4)?;
        let high = u64::from(self.word(at)?);
        Some(high << 32 | u64::from(self.word(at.checked_add(4)?)?))
    }
}

/// Stop with `why` when a pack has an `.idx` that cannot be used: what it holds is not
/// known then, and neither is what hangs below that. Asked before anything is removed.
/// For the packs that `skip` names it goes on, as git mostly does for those that stay.
pub(crate) fn refuse_damaged_index(
    repo: &Repository,
    why: &str,
    skip: &dyn Fn(&Path) -> bool,
) -> CliResult<()> {
    let hash_len = repo.object_format().digest_len();
    for idx in idx_files(repo)? {
        if skip(&idx.with_extension("")) {
            continue;
        }
        let bytes = match fs::read(&idx) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            read => read.map_err(|e| refusal(&idx, e))?,
        };
        if Table::new(&bytes, hash_len).is_none() && idx.with_extension("pack").exists() {
            eprintln!("error: index file {} is corrupt", idx.display());
            return Err(CliError::fatal(why));
        }
    }
    Ok(())
}

/// Whether the pack `base` is to stay as it is: it has a `.keep`, or `--keep-pack` names it.
pub(crate) fn is_to_stay(base: &Path, keep_packs: &[String]) -> bool {
    base.with_extension("keep").is_file() || is_named(base, keep_packs)
}

/// Whether `--keep-pack` names the pack `base`: only its file name with `.pack` counts.
pub(crate) fn is_named(base: &Path, keep_packs: &[String]) -> bool {
    let name = base.file_name().unwrap_or_default().to_string_lossy();
    keep_packs
        .iter()
        .any(|k| k.strip_suffix(".pack") == Some(&*name))
}

/// What of a pack is flushed to the disk before the pack gets its name: `core.fsync`.
pub(crate) fn flush_setting(common_dir: Option<&Path>) -> Flush {
    let config = arks_config::ConfigSet::load(common_dir);
    Flush::from_setting(config.get("core.fsync").as_deref())
}

#[cfg(test)]
mod tests {
    use super::crc32;

    #[test]
    fn crc32_in_any_pieces() {
        let text = b"The quick brown fox jumps over the lazy dog";
        for cut in 0..text.len() {
            let sum = crc32(crc32(!0, &text[..cut]), &text[cut..]);
            assert_eq!(!sum, 0x414f_a339);
        }
    }
}
