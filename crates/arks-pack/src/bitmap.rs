//! Pack and multi-pack reachability bitmap (`.bitmap` v1, EWAH v1) and reverse index
//! (`.rev` `RIDX` v1) reader.
//!
//! Primary:
//! - <https://git-scm.com/docs/gitformat-pack> (`pack-*.rev`, multi-pack-index reverse indexes)
//! - <https://git-scm.com/docs/bitmap-format> (`.bitmap` v1, EWAH serialization, optional sections)

use crate::checksum;
use crate::error::PackError;
use crate::idx::PackIndexView;
use crate::midx::MultiPackIndex;
use arks_hash::ObjectFormat;
use arks_oid::{Oid, OidHashSet};
use std::collections::HashMap;
use std::path::Path;

const RIDX_MAGIC: [u8; 4] = *b"RIDX";
const RIDX_VERSION: u32 = 1;
const RIDX_HEADER_LEN: usize = 12;

const BITMAP_MAGIC: [u8; 4] = *b"BITM";
const BITMAP_VERSION: u16 = 1;
const BITMAP_HEADER_FIXED_LEN: usize = 12;
const MIN_EWAH_BYTES: usize = 12;
const MIN_COMMIT_ENTRY_BYTES: usize = 6 + MIN_EWAH_BYTES;
const MIN_BIT_CAP: usize = 1usize << 26;

/// Required `.bitmap` header flag: full closure over the pack/MIDX DAG.
pub const BITMAP_OPT_FULL_DAG: u16 = 0x1;
/// Optional `.bitmap` header flag: trailing 32-bit pathname hash cache (`N * 4` bytes).
pub const BITMAP_OPT_HASH_CACHE: u16 = 0x4;
/// Optional `.bitmap` header flag: commit lookup table preceding hash cache.
pub const BITMAP_OPT_LOOKUP_TABLE: u16 = 0x10;
/// Optional `.bitmap` header flag: pseudo-merge bitmap section preceding lookup table.
pub const BITMAP_OPT_PSEUDO_MERGES: u16 = 0x20;
/// Hard safety limit on iterative XOR chain decompression depth.
pub const MAX_XOR_CHAIN: usize = 256;

const KNOWN_BITMAP_FLAGS: u16 = BITMAP_OPT_FULL_DAG
    | BITMAP_OPT_HASH_CACHE
    | BITMAP_OPT_LOOKUP_TABLE
    | BITMAP_OPT_PSEUDO_MERGES;

/// Dense bit vector backed by 64-bit words for EWAH decompression and reachability set algebra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitSet {
    words: Vec<u64>,
    bit_len: usize,
}

impl BitSet {
    /// Create a zeroed bitset covering `bit_len` bit positions (`0..bit_len`).
    pub fn new(bit_len: usize) -> Self {
        Self {
            words: vec![0u64; bit_len.div_ceil(64)],
            bit_len,
        }
    }

    /// Logical bit length of this bitset.
    pub fn bit_len(&self) -> usize {
        self.bit_len
    }

    /// Set bit `idx`, growing the backing storage if `idx >= self.bit_len`.
    pub fn set(&mut self, idx: usize) {
        if let Some(next_len) = idx.checked_add(1) {
            if next_len > self.bit_len {
                self.bit_len = next_len;
                let need_words = next_len.div_ceil(64);
                if self.words.len() < need_words {
                    self.words.resize(need_words, 0);
                }
            }
        }
        let word = idx / 64;
        let bit = idx % 64;
        if let Some(slot) = self.words.get_mut(word) {
            *slot |= 1u64 << bit;
        }
    }

    /// Clear bit `idx` if present.
    pub fn clear(&mut self, idx: usize) {
        if idx >= self.bit_len {
            return;
        }
        let word = idx / 64;
        let bit = idx % 64;
        if let Some(slot) = self.words.get_mut(word) {
            *slot &= !(1u64 << bit);
        }
    }

    /// Test whether bit `idx` is set.
    #[inline]
    pub fn contains(&self, idx: usize) -> bool {
        if idx >= self.bit_len {
            return false;
        }
        let word = idx / 64;
        let bit = idx % 64;
        self.words
            .get(word)
            .is_some_and(|w| (*w & (1u64 << bit)) != 0)
    }

    /// In-place set union (`self |= other`).
    pub fn or_assign(&mut self, other: &BitSet) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        if other.bit_len > self.bit_len {
            self.bit_len = other.bit_len;
        }
        for (dst, &src) in self.words.iter_mut().zip(other.words.iter()) {
            *dst |= src;
        }
    }

    /// In-place set intersection (`self &= other`).
    pub fn and_assign(&mut self, other: &BitSet) {
        for (i, dst) in self.words.iter_mut().enumerate() {
            let src = other.words.get(i).copied().unwrap_or(0);
            *dst &= src;
        }
    }

    /// In-place set difference (`self &= !other`).
    pub fn and_not_assign(&mut self, other: &BitSet) {
        for (dst, &src) in self.words.iter_mut().zip(other.words.iter()) {
            *dst &= !src;
        }
    }

    /// In-place symmetric difference (`self ^= other`).
    pub fn xor_assign(&mut self, other: &BitSet) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        if other.bit_len > self.bit_len {
            self.bit_len = other.bit_len;
        }
        for (dst, &src) in self.words.iter_mut().zip(other.words.iter()) {
            *dst ^= src;
        }
    }

    /// Total number of set bits.
    pub fn count_ones(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// Iterate over all set bit positions in ascending order.
    pub fn iter_ones(&self) -> impl Iterator<Item = usize> + '_ {
        BitSetOnes {
            words: &self.words,
            word_idx: 0,
            current: self.words.first().copied().unwrap_or(0),
        }
    }

    /// Check whether any bit at index `>= limit` is set.
    fn has_bit_at_or_above(&self, limit: usize) -> bool {
        let start_word = limit / 64;
        if start_word >= self.words.len() {
            return false;
        }
        let bit_rem = limit % 64;
        if bit_rem != 0 {
            let mask = !((1u64 << bit_rem) - 1);
            if self.words[start_word] & mask != 0 {
                return true;
            }
            return self.words[start_word + 1..].iter().any(|&w| w != 0);
        }
        self.words[start_word..].iter().any(|&w| w != 0)
    }
}

struct BitSetOnes<'a> {
    words: &'a [u64],
    word_idx: usize,
    current: u64,
}

impl Iterator for BitSetOnes<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        while self.current == 0 {
            self.word_idx += 1;
            self.current = *self.words.get(self.word_idx)?;
        }
        let tz = self.current.trailing_zeros() as usize;
        self.current &= self.current - 1;
        Some(self.word_idx * 64 + tz)
    }
}

/// Decode one EWAH v1 compressed bitmap starting at `bytes[offset..]`.
///
/// Returns `(bitset, next_offset)` where `next_offset` points immediately past
/// the 4-byte trailing `rlw_pos` field. Caps `bit_size` against `max_bits`
/// (rounded up to a 64-bit word boundary and floored at `1 << 26`) so malformed
/// bitmaps never panic or exhaust memory.
pub fn decode_ewah_at(
    bytes: &[u8],
    offset: usize,
    max_bits: usize,
) -> Result<(BitSet, usize), PackError> {
    let (bit_size, word_count, words_start, next_offset) =
        parse_ewah_bounds(bytes, offset, max_bits)?;
    let target_words = bit_size.div_ceil(64);
    let mut out_words: Vec<u64> = Vec::with_capacity(target_words);

    let mut w_idx = 0usize;
    while w_idx < word_count {
        let rlw_at = words_start
            .checked_add(
                w_idx
                    .checked_mul(8)
                    .ok_or(PackError::CorruptBitmap("ewah word offset overflow"))?,
            )
            .ok_or(PackError::CorruptBitmap("ewah word offset overflow"))?;
        let rlw =
            read_u64_be(bytes, rlw_at).ok_or(PackError::CorruptBitmap("ewah rlw truncated"))?;
        w_idx += 1;

        let running_bit = (rlw & 1) != 0;
        let running_len = usize::try_from((rlw >> 1) & 0xFFFF_FFFF)
            .map_err(|_| PackError::CorruptBitmap("ewah run length overflow"))?;
        let literal_words = usize::try_from(rlw >> 33)
            .map_err(|_| PackError::CorruptBitmap("ewah literal count overflow"))?;

        if literal_words > word_count - w_idx {
            return Err(PackError::CorruptBitmap("ewah literal words exceed buffer"));
        }

        let after_run = out_words
            .len()
            .checked_add(running_len)
            .ok_or(PackError::CorruptBitmap("ewah decoded length overflow"))?;
        let after_chunk = after_run
            .checked_add(literal_words)
            .ok_or(PackError::CorruptBitmap("ewah decoded length overflow"))?;
        if after_chunk > target_words {
            return Err(PackError::CorruptBitmap(
                "ewah decoded length exceeds bit_size",
            ));
        }

        let fill = if running_bit { u64::MAX } else { 0u64 };
        out_words.resize(after_run, fill);

        for _ in 0..literal_words {
            let lit_at = words_start
                .checked_add(
                    w_idx
                        .checked_mul(8)
                        .ok_or(PackError::CorruptBitmap("ewah literal offset overflow"))?,
                )
                .ok_or(PackError::CorruptBitmap("ewah literal offset overflow"))?;
            let lit = read_u64_be(bytes, lit_at)
                .ok_or(PackError::CorruptBitmap("ewah literal word truncated"))?;
            w_idx += 1;
            out_words.push(lit);
        }
    }

    if out_words.len() < target_words {
        out_words.resize(target_words, 0);
    }

    let rem = bit_size % 64;
    if rem != 0 {
        if let Some(last) = out_words.last_mut() {
            *last &= (1u64 << rem) - 1;
        }
    }

    Ok((
        BitSet {
            words: out_words,
            bit_len: bit_size,
        },
        next_offset,
    ))
}

/// Validate EWAH header/trailer bounds without decompressing words, returning `next_offset`.
fn skip_ewah_at(bytes: &[u8], offset: usize, max_bits: usize) -> Result<usize, PackError> {
    let (_, _, _, next_offset) = parse_ewah_bounds(bytes, offset, max_bits)?;
    Ok(next_offset)
}

fn parse_ewah_bounds(
    bytes: &[u8],
    offset: usize,
    max_bits: usize,
) -> Result<(usize, usize, usize, usize), PackError> {
    let bit_size_u32 =
        read_u32_be(bytes, offset).ok_or(PackError::CorruptBitmap("ewah bit_size truncated"))?;
    let words_count_at = offset
        .checked_add(4)
        .ok_or(PackError::CorruptBitmap("ewah header overflow"))?;
    let word_count_u32 = read_u32_be(bytes, words_count_at)
        .ok_or(PackError::CorruptBitmap("ewah word_count truncated"))?;

    let bit_size = usize::try_from(bit_size_u32)
        .map_err(|_| PackError::CorruptBitmap("ewah bit_size overflow"))?;
    let word_count = usize::try_from(word_count_u32)
        .map_err(|_| PackError::CorruptBitmap("ewah word_count overflow"))?;

    let aligned_max = max_bits.div_ceil(64).saturating_mul(64);
    let bit_cap = if max_bits > 0 {
        aligned_max.max(64)
    } else {
        MIN_BIT_CAP
    };
    if bit_size > bit_cap {
        return Err(PackError::CorruptBitmap("ewah bit_size exceeds limit"));
    }

    let words_start = offset
        .checked_add(8)
        .ok_or(PackError::CorruptBitmap("ewah words start overflow"))?;
    let words_bytes = word_count
        .checked_mul(8)
        .ok_or(PackError::CorruptBitmap("ewah words byte length overflow"))?;
    let rlw_pos_at = words_start
        .checked_add(words_bytes)
        .ok_or(PackError::CorruptBitmap("ewah rlw_pos offset overflow"))?;
    let next_offset = rlw_pos_at
        .checked_add(4)
        .ok_or(PackError::CorruptBitmap("ewah end offset overflow"))?;
    if next_offset > bytes.len() {
        return Err(PackError::CorruptBitmap("ewah stream truncated"));
    }

    let rlw_pos = usize::try_from(
        read_u32_be(bytes, rlw_pos_at).ok_or(PackError::CorruptBitmap("ewah rlw_pos truncated"))?,
    )
    .map_err(|_| PackError::CorruptBitmap("ewah rlw_pos overflow"))?;
    if word_count == 0 {
        if bit_size != 0 || rlw_pos != 0 {
            return Err(PackError::CorruptBitmap("empty ewah with non-zero state"));
        }
    } else if rlw_pos >= word_count {
        return Err(PackError::CorruptBitmap("ewah rlw_pos out of range"));
    }

    Ok((bit_size, word_count, words_start, next_offset))
}

/// Zero-copy reader for Git pack reverse-index files (`pack-*.rev`, `RIDX` v1).
#[derive(Debug, Clone)]
pub struct RevIndexView {
    bytes: Vec<u8>,
    count: usize,
    table_end: usize,
    hash_len: usize,
}

impl RevIndexView {
    /// Parse and strictly validate a `RIDX` v1 reverse-index buffer.
    pub fn from_bytes(bytes: Vec<u8>, format: ObjectFormat) -> Result<Self, PackError> {
        let hash_len = format.digest_len();
        let trailer_len = hash_len
            .checked_mul(2)
            .ok_or(PackError::CorruptBitmap("rev trailer overflow"))?;
        let min_len = RIDX_HEADER_LEN
            .checked_add(trailer_len)
            .ok_or(PackError::CorruptBitmap("rev header overflow"))?;
        if bytes.len() < min_len {
            return Err(PackError::CorruptBitmap("rev index truncated"));
        }
        if bytes.get(..4) != Some(&RIDX_MAGIC[..]) {
            return Err(PackError::CorruptBitmap("bad rev index signature"));
        }
        let version = read_u32_be(&bytes, 4)
            .ok_or(PackError::CorruptBitmap("rev index version truncated"))?;
        if version != RIDX_VERSION {
            return Err(PackError::CorruptBitmap("unsupported rev index version"));
        }
        let hash_id = read_u32_be(&bytes, 8)
            .ok_or(PackError::CorruptBitmap("rev index hash id truncated"))?;
        if hash_id != expected_hash_id_u32(format) {
            return Err(PackError::CorruptBitmap("rev index hash id mismatch"));
        }

        let body_end = bytes
            .len()
            .checked_sub(hash_len)
            .ok_or(PackError::CorruptBitmap("rev index checksum truncated"))?;
        let body = bytes
            .get(..body_end)
            .ok_or(PackError::CorruptBitmap("rev index body out of bounds"))?;
        let file_sum = bytes
            .get(body_end..)
            .ok_or(PackError::CorruptBitmap("rev index checksum out of bounds"))?;
        if !checksum::checksum_matches(body, file_sum, format) {
            return Err(PackError::CorruptBitmap("rev index checksum mismatch"));
        }

        let table_end = body_end
            .checked_sub(hash_len)
            .ok_or(PackError::CorruptBitmap(
                "rev index pack checksum truncated",
            ))?;
        let table_bytes = table_end
            .checked_sub(RIDX_HEADER_LEN)
            .ok_or(PackError::CorruptBitmap("rev index table truncated"))?;
        if table_bytes % 4 != 0 {
            return Err(PackError::CorruptBitmap(
                "rev index table length not divisible by 4",
            ));
        }
        let count = table_bytes / 4;

        Ok(Self {
            bytes,
            count,
            table_end,
            hash_len,
        })
    }

    /// Open and strictly validate a `RIDX` v1 `.rev` file from disk.
    pub fn open(path: &Path, format: ObjectFormat) -> Result<Self, PackError> {
        let bytes = std::fs::read(path).map_err(|e| PackError::Io(e.to_string()))?;
        Self::from_bytes(bytes, format)
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Checksum of the corresponding `.pack` file stored in the `.rev` trailer.
    pub fn pack_checksum(&self) -> &[u8] {
        let end = self.table_end.saturating_add(self.hash_len);
        self.bytes.get(self.table_end..end).unwrap_or(&[])
    }

    /// Map pack-order position `pack_pos` to its `.idx` OID-table position.
    pub fn idx_pos_at(&self, pack_pos: u32) -> Option<u32> {
        let pos = pack_pos as usize;
        if pos >= self.count {
            return None;
        }
        let at = RIDX_HEADER_LEN.checked_add(pos.checked_mul(4)?)?;
        let idx_pos = read_u32_be(&self.bytes, at)?;
        if (idx_pos as usize) >= self.count {
            return None;
        }
        Some(idx_pos)
    }
}

#[derive(Debug, Clone, Copy)]
struct CommitEntry {
    commit_pos: u32,
    xor_offset: u8,
    flags: u8,
    ewah_start: usize,
    ewah_end: usize,
}

/// Lazy-decompression reader for a Git pack or MIDX `.bitmap` v1 file.
#[derive(Debug, Clone)]
pub struct PackBitmap {
    bytes: Vec<u8>,
    flags: u16,
    object_count: usize,
    pack_or_midx_checksum: Vec<u8>,
    type_commits: BitSet,
    type_trees: BitSet,
    type_blobs: BitSet,
    type_tags: BitSet,
    entries: Vec<CommitEntry>,
    pos_to_entry: HashMap<u32, usize>,
    hash_cache: Option<(usize, usize)>,
}

impl PackBitmap {
    /// Required header flag constant (mirrors module-level [`BITMAP_OPT_FULL_DAG`]).
    pub const BITMAP_OPT_FULL_DAG: u16 = BITMAP_OPT_FULL_DAG;
    /// Optional name-hash cache flag (mirrors module-level [`BITMAP_OPT_HASH_CACHE`]).
    pub const BITMAP_OPT_HASH_CACHE: u16 = BITMAP_OPT_HASH_CACHE;
    /// Optional lookup table flag (mirrors module-level [`BITMAP_OPT_LOOKUP_TABLE`]).
    pub const BITMAP_OPT_LOOKUP_TABLE: u16 = BITMAP_OPT_LOOKUP_TABLE;
    /// Optional pseudo-merges flag (mirrors module-level [`BITMAP_OPT_PSEUDO_MERGES`]).
    pub const BITMAP_OPT_PSEUDO_MERGES: u16 = BITMAP_OPT_PSEUDO_MERGES;
    /// Maximum iterative XOR chain depth (mirrors module-level [`MAX_XOR_CHAIN`]).
    pub const MAX_XOR_CHAIN: usize = MAX_XOR_CHAIN;

    /// Parse and strictly validate a `.bitmap` v1 file for a pack/MIDX containing
    /// `object_count` objects, lazily indexing commit entries without decompressing them.
    pub fn from_bytes(
        bytes: Vec<u8>,
        format: ObjectFormat,
        object_count: usize,
    ) -> Result<Self, PackError> {
        let hash_len = format.digest_len();
        let header_end = BITMAP_HEADER_FIXED_LEN
            .checked_add(hash_len)
            .ok_or(PackError::CorruptBitmap("bitmap header length overflow"))?;
        let min_len = header_end
            .checked_add(hash_len)
            .ok_or(PackError::CorruptBitmap("bitmap minimum length overflow"))?;
        if bytes.len() < min_len {
            return Err(PackError::CorruptBitmap("bitmap header truncated"));
        }
        if bytes.get(..4) != Some(&BITMAP_MAGIC[..]) {
            return Err(PackError::CorruptBitmap("bad bitmap signature"));
        }
        let version =
            read_u16_be(&bytes, 4).ok_or(PackError::CorruptBitmap("bitmap version truncated"))?;
        if version != BITMAP_VERSION {
            return Err(PackError::CorruptBitmap("unsupported bitmap version"));
        }
        let flags =
            read_u16_be(&bytes, 6).ok_or(PackError::CorruptBitmap("bitmap flags truncated"))?;
        if flags & BITMAP_OPT_FULL_DAG == 0 {
            return Err(PackError::CorruptBitmap(
                "missing required BITMAP_OPT_FULL_DAG flag",
            ));
        }
        if flags & !KNOWN_BITMAP_FLAGS != 0 {
            return Err(PackError::CorruptBitmap("unsupported bitmap flags"));
        }
        let entry_count_u32 = read_u32_be(&bytes, 8)
            .ok_or(PackError::CorruptBitmap("bitmap entry count truncated"))?;
        let entry_count = usize::try_from(entry_count_u32).map_err(|_| PackError::CountOverflow)?;

        let body_end = bytes
            .len()
            .checked_sub(hash_len)
            .ok_or(PackError::CorruptBitmap("bitmap trailer truncated"))?;
        let body = bytes
            .get(..body_end)
            .ok_or(PackError::CorruptBitmap("bitmap body out of bounds"))?;
        let trailer = bytes
            .get(body_end..)
            .ok_or(PackError::CorruptBitmap("bitmap trailer out of bounds"))?;
        if !checksum::checksum_matches(body, trailer, format) {
            return Err(PackError::CorruptBitmap("bitmap checksum mismatch"));
        }

        let pack_or_midx_checksum = bytes
            .get(BITMAP_HEADER_FIXED_LEN..header_end)
            .ok_or(PackError::CorruptBitmap("bitmap target checksum truncated"))?
            .to_vec();

        // Peel optional trailing sections from `body_end` backwards in gitformat order:
        // [pseudo-merges] [lookup-table] [hash-cache] [trailing-checksum].
        let mut entries_end = body_end;
        let hash_cache = if flags & BITMAP_OPT_HASH_CACHE != 0 {
            let cache_len = object_count
                .checked_mul(4)
                .ok_or(PackError::CorruptBitmap("hash cache size overflow"))?;
            let start = entries_end
                .checked_sub(cache_len)
                .ok_or(PackError::CorruptBitmap("hash cache truncated"))?;
            if start < header_end {
                return Err(PackError::CorruptBitmap("hash cache overlaps header"));
            }
            let range = (start, entries_end);
            entries_end = start;
            Some(range)
        } else {
            None
        };

        if flags & BITMAP_OPT_LOOKUP_TABLE != 0 {
            let table_len = entry_count
                .checked_mul(16)
                .ok_or(PackError::CorruptBitmap("lookup table size overflow"))?;
            let start = entries_end
                .checked_sub(table_len)
                .ok_or(PackError::CorruptBitmap("lookup table truncated"))?;
            if start < header_end {
                return Err(PackError::CorruptBitmap("lookup table overlaps header"));
            }
            entries_end = start;
        }

        if flags & BITMAP_OPT_PSEUDO_MERGES != 0 {
            let meta_start = entries_end
                .checked_sub(24)
                .ok_or(PackError::CorruptBitmap("pseudo-merge metadata truncated"))?;
            if meta_start < header_end {
                return Err(PackError::CorruptBitmap(
                    "pseudo-merge metadata overlaps header",
                ));
            }
            let ext_size_u64 = read_u64_be(&bytes, entries_end - 8).ok_or(
                PackError::CorruptBitmap("pseudo-merge extension size truncated"),
            )?;
            let ext_size = usize::try_from(ext_size_u64)
                .map_err(|_| PackError::CorruptBitmap("pseudo-merge extension size overflow"))?;
            if ext_size < 24 {
                return Err(PackError::CorruptBitmap(
                    "pseudo-merge extension size too small",
                ));
            }
            let start = entries_end
                .checked_sub(ext_size)
                .ok_or(PackError::CorruptBitmap("pseudo-merge section truncated"))?;
            if start < header_end {
                return Err(PackError::CorruptBitmap(
                    "pseudo-merge section overlaps header",
                ));
            }
            entries_end = start;
        }

        let payload = bytes
            .get(..entries_end)
            .ok_or(PackError::CorruptBitmap("bitmap payload out of bounds"))?;
        let mut cursor = header_end;

        let (type_commits, next) = decode_ewah_at(payload, cursor, object_count)?;
        cursor = next;
        let (type_trees, next) = decode_ewah_at(payload, cursor, object_count)?;
        cursor = next;
        let (type_blobs, next) = decode_ewah_at(payload, cursor, object_count)?;
        cursor = next;
        let (type_tags, next) = decode_ewah_at(payload, cursor, object_count)?;
        cursor = next;

        if type_commits.has_bit_at_or_above(object_count)
            || type_trees.has_bit_at_or_above(object_count)
            || type_blobs.has_bit_at_or_above(object_count)
            || type_tags.has_bit_at_or_above(object_count)
        {
            return Err(PackError::CorruptBitmap(
                "type bitmap contains out-of-range bit",
            ));
        }

        let remaining = entries_end.saturating_sub(cursor);
        let min_entries_bytes = entry_count
            .checked_mul(MIN_COMMIT_ENTRY_BYTES)
            .ok_or(PackError::CorruptBitmap("entry table size overflow"))?;
        if min_entries_bytes > remaining {
            return Err(PackError::CorruptBitmap(
                "bitmap entry count exceeds payload size",
            ));
        }

        let mut entries = Vec::with_capacity(entry_count);
        let mut pos_to_entry = HashMap::with_capacity(entry_count);

        for idx in 0..entry_count {
            let entry_hdr_end = cursor
                .checked_add(6)
                .ok_or(PackError::CorruptBitmap("commit entry offset overflow"))?;
            if entry_hdr_end > entries_end {
                return Err(PackError::CorruptBitmap("commit entry header truncated"));
            }
            let commit_pos = read_u32_be(payload, cursor)
                .ok_or(PackError::CorruptBitmap("commit position truncated"))?;
            if (commit_pos as usize) >= object_count {
                return Err(PackError::CorruptBitmap("commit position out of range"));
            }
            let xor_offset = payload[cursor + 4];
            let entry_flags = payload[cursor + 5];
            let ewah_start = entry_hdr_end;
            let ewah_end = skip_ewah_at(payload, ewah_start, object_count)?;

            if pos_to_entry.insert(commit_pos, idx).is_some() {
                return Err(PackError::CorruptBitmap("duplicate commit entry"));
            }
            entries.push(CommitEntry {
                commit_pos,
                xor_offset,
                flags: entry_flags,
                ewah_start,
                ewah_end,
            });
            cursor = ewah_end;
        }

        if cursor != entries_end {
            return Err(PackError::CorruptBitmap(
                "trailing bytes after commit bitmap entries",
            ));
        }

        Ok(Self {
            bytes,
            flags,
            object_count,
            pack_or_midx_checksum,
            type_commits,
            type_trees,
            type_blobs,
            type_tags,
            entries,
            pos_to_entry,
            hash_cache,
        })
    }

    /// Open and strictly validate a `.bitmap` v1 file from disk.
    pub fn open(path: &Path, format: ObjectFormat, object_count: usize) -> Result<Self, PackError> {
        let bytes = std::fs::read(path).map_err(|e| PackError::Io(e.to_string()))?;
        Self::from_bytes(bytes, format, object_count)
    }

    /// Decompress the full reachability bitmap for the commit at index/MIDX position
    /// `commit_pos`, iteratively resolving any XOR compression chain up to `MAX_XOR_CHAIN`.
    pub fn commit_bitmap(&self, commit_pos: u32) -> Result<Option<BitSet>, PackError> {
        let Some(&start_idx) = self.pos_to_entry.get(&commit_pos) else {
            return Ok(None);
        };

        let mut chain = Vec::new();
        let mut cur = start_idx;
        loop {
            if chain.len() >= MAX_XOR_CHAIN {
                return Err(PackError::CorruptBitmap("xor chain cycle or overflow"));
            }
            chain.push(cur);
            let entry = self
                .entries
                .get(cur)
                .ok_or(PackError::CorruptBitmap("commit entry index out of bounds"))?;
            if entry.xor_offset == 0 {
                break;
            }
            let prev = cur
                .checked_sub(usize::from(entry.xor_offset))
                .ok_or(PackError::CorruptBitmap("xor chain cycle or overflow"))?;
            if prev >= cur || chain.contains(&prev) {
                return Err(PackError::CorruptBitmap("xor chain cycle or overflow"));
            }
            cur = prev;
        }

        let mut iter = chain.into_iter().rev();
        let base_idx = iter
            .next()
            .ok_or(PackError::CorruptBitmap("empty xor chain"))?;
        let base_entry = self
            .entries
            .get(base_idx)
            .ok_or(PackError::CorruptBitmap("commit entry index out of bounds"))?;
        let base_slice = self
            .bytes
            .get(..base_entry.ewah_end)
            .ok_or(PackError::CorruptBitmap("commit ewah slice out of bounds"))?;
        let (mut acc, base_end) =
            decode_ewah_at(base_slice, base_entry.ewah_start, self.object_count)?;
        if base_end != base_entry.ewah_end {
            return Err(PackError::CorruptBitmap("commit ewah length mismatch"));
        }

        for idx in iter {
            let entry = self
                .entries
                .get(idx)
                .ok_or(PackError::CorruptBitmap("commit entry index out of bounds"))?;
            let slice = self
                .bytes
                .get(..entry.ewah_end)
                .ok_or(PackError::CorruptBitmap("commit ewah slice out of bounds"))?;
            let (delta, delta_end) = decode_ewah_at(slice, entry.ewah_start, self.object_count)?;
            if delta_end != entry.ewah_end {
                return Err(PackError::CorruptBitmap("commit ewah length mismatch"));
            }
            acc.xor_assign(&delta);
        }

        if acc.has_bit_at_or_above(self.object_count) {
            return Err(PackError::CorruptBitmap(
                "commit bitmap contains out-of-range bit",
            ));
        }

        Ok(Some(acc))
    }

    /// Return the per-entry flags byte for the commit at `commit_pos`, if indexed.
    pub fn commit_flags(&self, commit_pos: u32) -> Option<u8> {
        let &idx = self.pos_to_entry.get(&commit_pos)?;
        let entry = self.entries.get(idx)?;
        debug_assert_eq!(entry.commit_pos, commit_pos);
        Some(entry.flags)
    }

    /// Header flags bitmask (`BITMAP_OPT_*`).
    pub fn flags(&self) -> u16 {
        self.flags
    }

    pub fn type_commits(&self) -> &BitSet {
        &self.type_commits
    }

    pub fn type_trees(&self) -> &BitSet {
        &self.type_trees
    }

    pub fn type_blobs(&self) -> &BitSet {
        &self.type_blobs
    }

    pub fn type_tags(&self) -> &BitSet {
        &self.type_tags
    }

    /// Look up the cached 32-bit pathname hash for `bit_pos` when `BITMAP_OPT_HASH_CACHE`
    /// is present.
    pub fn name_hash_at(&self, bit_pos: u32) -> Option<u32> {
        let (start, end) = self.hash_cache?;
        let slice = self.bytes.get(start..end)?;
        let at = (bit_pos as usize).checked_mul(4)?;
        read_u32_be(slice, at)
    }

    /// Checksum of the owning packfile or multi-pack-index recorded in the bitmap header.
    pub fn checksum(&self) -> &[u8] {
        &self.pack_or_midx_checksum
    }

    /// Number of indexed commit bitmap entries.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }
}

#[derive(Debug, Clone)]
enum PackOrder {
    Rev(RevIndexView),
    Computed(Vec<u32>),
}

impl PackOrder {
    fn idx_pos_at(&self, bit_pos: u32) -> Option<u32> {
        match self {
            Self::Rev(rev) => rev.idx_pos_at(bit_pos),
            Self::Computed(table) => table.get(bit_pos as usize).copied(),
        }
    }
}

#[derive(Debug, Clone)]
struct MidxBitmap {
    midx: MultiPackIndex,
    bitmap: PackBitmap,
    midx_to_bit: Vec<u32>,
}

#[derive(Debug, Clone)]
struct SinglePackBitmap {
    idx: PackIndexView,
    oids: Vec<Oid>,
    pack_order: PackOrder,
    idx_to_bit: Vec<u32>,
    bitmap: PackBitmap,
}

#[derive(Debug, Clone)]
enum BitmapBackend {
    Midx(MidxBitmap),
    SinglePack(SinglePackBitmap),
}

/// High-level reachability bitmap index backed by either a MIDX bitmap or a single-pack bitmap.
#[derive(Debug, Clone)]
pub struct BitmapIndex {
    backend: BitmapBackend,
}

impl BitmapIndex {
    /// Discover and strictly validate a repository's reachability bitmap under `objects_dir`.
    ///
    /// Resolution order:
    /// 1. `objects/pack/multi-pack-index` + `objects/pack/multi-pack-index-<midx_hex>.bitmap`
    ///    (requiring `midx.has_ridx()` and matching checksums).
    /// 2. `objects/pack/pack-*.bitmap` paired with matching `pack-*.idx` (and `pack-*.rev`
    ///    when present, otherwise deriving pack-offset order from the `.idx`).
    ///
    /// Fails closed by returning `None` on any missing, corrupt, or mismatched artifact.
    pub fn open(objects_dir: &Path, format: ObjectFormat) -> Option<Self> {
        let pack_dir = objects_dir.join("pack");
        if !pack_dir.is_dir() {
            return None;
        }

        if let Some(midx_index) = Self::try_open_midx(&pack_dir, format) {
            return Some(midx_index);
        }

        Self::try_open_single_pack(&pack_dir, format)
    }

    fn try_open_midx(pack_dir: &Path, format: ObjectFormat) -> Option<Self> {
        let midx_path = pack_dir.join("multi-pack-index");
        if !midx_path.is_file() {
            return None;
        }
        let midx = MultiPackIndex::open(&midx_path, format).ok()?;
        if !midx.has_ridx() {
            return None;
        }
        for idx_name in midx.pack_names() {
            let pack_name = idx_name
                .strip_suffix(".idx")
                .map(|s| format!("{s}.pack"))
                .unwrap_or_else(|| idx_name.clone());
            if !pack_dir.join(pack_name).is_file() {
                return None;
            }
        }
        let midx_hex = encode_hex_lower(midx.checksum());
        let bitmap_path = pack_dir.join(format!("multi-pack-index-{midx_hex}.bitmap"));
        if !bitmap_path.is_file() {
            return None;
        }
        let bitmap = PackBitmap::open(&bitmap_path, format, midx.len()).ok()?;
        if bitmap.checksum() != midx.checksum() {
            return None;
        }

        let count = midx.len();
        let mut midx_to_bit = vec![u32::MAX; count];
        for bit_pos in 0..count {
            let bit_u32 = u32::try_from(bit_pos).ok()?;
            let midx_pos = midx.ridx_to_midx(bit_u32)? as usize;
            let slot = midx_to_bit.get_mut(midx_pos)?;
            if *slot != u32::MAX {
                return None;
            }
            *slot = bit_u32;
        }

        Some(Self {
            backend: BitmapBackend::Midx(MidxBitmap {
                midx,
                bitmap,
                midx_to_bit,
            }),
        })
    }

    fn try_open_single_pack(pack_dir: &Path, format: ObjectFormat) -> Option<Self> {
        let entries = std::fs::read_dir(pack_dir).ok()?;
        let mut bitmap_names: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("pack-") && name.ends_with(".bitmap") {
                bitmap_names.push(name);
            }
        }
        bitmap_names.sort();

        for name in bitmap_names {
            let Some(stem) = name.strip_suffix(".bitmap") else {
                continue;
            };
            if let Some(loaded) = Self::load_single_pack_candidate(pack_dir, stem, format) {
                return Some(loaded);
            }
        }
        None
    }

    fn load_single_pack_candidate(
        pack_dir: &Path,
        stem: &str,
        format: ObjectFormat,
    ) -> Option<Self> {
        let pack_path = pack_dir.join(format!("{stem}.pack"));
        let idx_path = pack_dir.join(format!("{stem}.idx"));
        let bitmap_path = pack_dir.join(format!("{stem}.bitmap"));
        if !pack_path.is_file() || !idx_path.is_file() || !bitmap_path.is_file() {
            return None;
        }

        let idx_bytes = std::fs::read(&idx_path).ok()?;
        let hash_len = format.digest_len();
        let min_idx_len = 8usize
            .checked_add(256 * 4)?
            .checked_add(hash_len.checked_mul(2)?)?;
        if idx_bytes.len() < min_idx_len {
            return None;
        }
        let idx_sum_at = idx_bytes.len().checked_sub(hash_len)?;
        let pack_sum_at = idx_sum_at.checked_sub(hash_len)?;
        if !checksum::checksum_matches(&idx_bytes[..idx_sum_at], &idx_bytes[idx_sum_at..], format) {
            return None;
        }
        let pack_checksum = idx_bytes[pack_sum_at..idx_sum_at].to_vec();

        let idx = PackIndexView::from_bytes(idx_bytes, format).ok()?;
        let count = idx.len();

        let bitmap = PackBitmap::open(&bitmap_path, format, count).ok()?;
        if bitmap.checksum() != pack_checksum.as_slice() {
            return None;
        }

        let rev_path = pack_dir.join(format!("{stem}.rev"));
        let (oids, pack_order, idx_to_bit) = if rev_path.is_file() {
            let rev = RevIndexView::open(&rev_path, format).ok()?;
            if rev.len() != count || rev.pack_checksum() != pack_checksum.as_slice() {
                return None;
            }
            let oids: Vec<Oid> = idx.iter_oids().collect();
            if oids.len() != count || !is_strictly_sorted(&oids) {
                return None;
            }
            let mut idx_to_bit = vec![u32::MAX; count];
            for bit_pos in 0..count {
                let bit_u32 = u32::try_from(bit_pos).ok()?;
                let idx_pos = rev.idx_pos_at(bit_u32)? as usize;
                let slot = idx_to_bit.get_mut(idx_pos)?;
                if *slot != u32::MAX {
                    return None;
                }
                *slot = bit_u32;
            }
            (oids, PackOrder::Rev(rev), idx_to_bit)
        } else {
            let mut oids = Vec::with_capacity(count);
            let mut by_offset: Vec<(u64, u32)> = Vec::with_capacity(count);
            for (i, (oid, off)) in idx.iter_oid_offsets().enumerate() {
                let idx_u32 = u32::try_from(i).ok()?;
                oids.push(oid);
                by_offset.push((off, idx_u32));
            }
            if oids.len() != count || !is_strictly_sorted(&oids) {
                return None;
            }
            by_offset.sort_unstable_by_key(|&(off, idx_pos)| (off, idx_pos));
            let mut pack_to_idx = Vec::with_capacity(count);
            let mut idx_to_bit = vec![u32::MAX; count];
            for (bit_pos, &(_, idx_pos)) in by_offset.iter().enumerate() {
                let bit_u32 = u32::try_from(bit_pos).ok()?;
                pack_to_idx.push(idx_pos);
                let slot = idx_to_bit.get_mut(idx_pos as usize)?;
                *slot = bit_u32;
            }
            (oids, PackOrder::Computed(pack_to_idx), idx_to_bit)
        };

        Some(Self {
            backend: BitmapBackend::SinglePack(SinglePackBitmap {
                idx,
                oids,
                pack_order,
                idx_to_bit,
                bitmap,
            }),
        })
    }

    fn bitmap(&self) -> &PackBitmap {
        match &self.backend {
            BitmapBackend::Midx(m) => &m.bitmap,
            BitmapBackend::SinglePack(s) => &s.bitmap,
        }
    }

    fn index_pos_of(&self, oid: &Oid) -> Option<u32> {
        match &self.backend {
            BitmapBackend::Midx(m) => m.midx.lookup_pos(oid),
            BitmapBackend::SinglePack(s) => {
                if oid.kind() != checksum::oid_kind(s.idx.format()) {
                    return None;
                }
                let pos = s
                    .oids
                    .binary_search_by(|entry| entry.as_bytes().cmp(oid.as_bytes()))
                    .ok()?;
                u32::try_from(pos).ok()
            }
        }
    }

    fn bit_pos_of_index(&self, index_pos: u32) -> Option<u32> {
        let idx = index_pos as usize;
        match &self.backend {
            BitmapBackend::Midx(m) => m.midx_to_bit.get(idx).copied(),
            BitmapBackend::SinglePack(s) => s.idx_to_bit.get(idx).copied(),
        }
    }

    /// Total number of objects covered by this bitmap index.
    pub fn object_count(&self) -> usize {
        match &self.backend {
            BitmapBackend::Midx(m) => m.midx.len(),
            BitmapBackend::SinglePack(s) => s.idx.len(),
        }
    }

    /// Map an object ID to its bitmap bit position (pack or pseudo-pack order).
    pub fn bit_pos_of(&self, oid: &Oid) -> Option<u32> {
        let index_pos = self.index_pos_of(oid)?;
        self.bit_pos_of_index(index_pos)
    }

    /// Map a bitmap bit position back to its object ID.
    pub fn oid_at_bit(&self, bit_pos: u32) -> Option<Oid> {
        match &self.backend {
            BitmapBackend::Midx(m) => {
                let midx_pos = m.midx.ridx_to_midx(bit_pos)?;
                m.midx.oid_at(midx_pos)
            }
            BitmapBackend::SinglePack(s) => {
                let idx_pos = s.pack_order.idx_pos_at(bit_pos)?;
                s.oids.get(idx_pos as usize).copied()
            }
        }
    }

    /// Look up the cached 32-bit pathname hash for `bit_pos`, if `BITMAP_OPT_HASH_CACHE` is present.
    pub fn name_hash_at_bit(&self, bit_pos: u32) -> Option<u32> {
        self.bitmap().name_hash_at(bit_pos)
    }

    pub fn type_commits(&self) -> &BitSet {
        self.bitmap().type_commits()
    }

    pub fn type_trees(&self) -> &BitSet {
        self.bitmap().type_trees()
    }

    pub fn type_blobs(&self) -> &BitSet {
        self.bitmap().type_blobs()
    }

    pub fn type_tags(&self) -> &BitSet {
        self.bitmap().type_tags()
    }

    /// Build the reachable object bitset from `tips`, walking unbitmapped commits via
    /// `parents_of` until every branch hits a bitmapped commit or a root commit.
    ///
    /// Returns `(covered_bits, extra_unbitmapped_commits)` where `extra_unbitmapped_commits`
    /// is strictly disjoint from `covered_bits`. Returns `None` fail-closed if any visited
    /// commit is missing from the bitmap's pack/MIDX, is not a commit, has a corrupt bitmap
    /// entry, or if `parents_of` returns `None`.
    pub fn build_reachable_bitmap<F>(
        &self,
        tips: &[Oid],
        parents_of: &mut F,
    ) -> Option<(BitSet, OidHashSet)>
    where
        F: FnMut(&Oid) -> Option<Vec<Oid>>,
    {
        let mut covered = BitSet::new(self.object_count());
        let mut extra_commits = OidHashSet::default();
        let mut visited = OidHashSet::default();
        let mut stack: Vec<Oid> = tips.to_vec();

        while let Some(oid) = stack.pop() {
            let index_pos = self.index_pos_of(&oid)?;
            let bit_pos = self.bit_pos_of_index(index_pos)? as usize;
            if !self.type_commits().contains(bit_pos) {
                return None;
            }
            if covered.contains(bit_pos) {
                continue;
            }
            if !visited.insert(oid) {
                continue;
            }

            match self.bitmap().commit_bitmap(index_pos) {
                Ok(Some(bm)) => {
                    covered.or_assign(&bm);
                }
                Ok(None) => {
                    extra_commits.insert(oid);
                    let parents = parents_of(&oid)?;
                    stack.extend(parents);
                }
                Err(_) => return None,
            }
        }

        // Remove any unbitmapped commit that became covered by a subsequently merged bitmap.
        extra_commits.retain(|oid| {
            self.bit_pos_of(oid)
                .is_none_or(|b| !covered.contains(b as usize))
        });

        Some((covered, extra_commits))
    }

    /// Count commits reachable from `include` and not reachable from `exclude`.
    ///
    /// Returns `None` fail-closed whenever the bitmap cannot answer authoritatively
    /// so the caller can fall back cleanly to a full revision walk.
    pub fn count_reachable_commits<F>(
        &self,
        include: &[Oid],
        exclude: &[Oid],
        parents_of: &mut F,
    ) -> Option<usize>
    where
        F: FnMut(&Oid) -> Option<Vec<Oid>>,
    {
        if include.is_empty() {
            return Some(0);
        }
        let (inc_bits, inc_extra) = self.build_reachable_bitmap(include, parents_of)?;
        let (exc_bits, exc_extra) = if exclude.is_empty() {
            (BitSet::new(self.object_count()), OidHashSet::default())
        } else {
            self.build_reachable_bitmap(exclude, parents_of)?
        };

        let mut diff_bits = inc_bits;
        diff_bits.and_assign(self.type_commits());
        diff_bits.and_not_assign(&exc_bits);
        for oid in &exc_extra {
            if let Some(bit) = self.bit_pos_of(oid) {
                diff_bits.clear(bit as usize);
            }
        }

        let mut extra_only = 0usize;
        for oid in &inc_extra {
            if exc_extra.contains(oid) {
                continue;
            }
            if let Some(bit) = self.bit_pos_of(oid) {
                if exc_bits.contains(bit as usize) {
                    continue;
                }
            }
            extra_only += 1;
        }

        Some(diff_bits.count_ones() + extra_only)
    }

    /// Collect reachable `(Oid, name_hash)` pairs filtered by object kind when every
    /// reachable commit is covered by stored commit bitmaps.
    ///
    /// Returns `None` fail-closed if unbitmapped include commits exist (whose trees/blobs
    /// could be omitted) or if unbitmapped exclude commits exist while non-commit object
    /// types are requested, so callers safely fall back to a full object graph walk.
    #[allow(clippy::too_many_arguments)]
    pub fn collect_reachable_oids<F>(
        &self,
        include: &[Oid],
        exclude: &[Oid],
        include_commits: bool,
        include_trees: bool,
        include_blobs: bool,
        include_tags: bool,
        parents_of: &mut F,
    ) -> Option<Vec<(Oid, u32)>>
    where
        F: FnMut(&Oid) -> Option<Vec<Oid>>,
    {
        if include.is_empty() {
            return Some(Vec::new());
        }
        let (mut result, inc_extra) = self.build_reachable_bitmap(include, parents_of)?;
        if !inc_extra.is_empty() {
            return None;
        }

        if !exclude.is_empty() {
            let (exc_bits, exc_extra) = self.build_reachable_bitmap(exclude, parents_of)?;
            if !exc_extra.is_empty() {
                if include_trees || include_blobs || include_tags {
                    return None;
                }
                result.and_not_assign(&exc_bits);
                for oid in &exc_extra {
                    if let Some(bit) = self.bit_pos_of(oid) {
                        result.clear(bit as usize);
                    }
                }
            } else {
                result.and_not_assign(&exc_bits);
            }
        }

        let mut type_mask = BitSet::new(self.object_count());
        if include_commits {
            type_mask.or_assign(self.type_commits());
        }
        if include_trees {
            type_mask.or_assign(self.type_trees());
        }
        if include_blobs {
            type_mask.or_assign(self.type_blobs());
        }
        if include_tags {
            type_mask.or_assign(self.type_tags());
        }
        result.and_assign(&type_mask);

        let mut out = Vec::with_capacity(result.count_ones());
        for bit in result.iter_ones() {
            let bit_u32 = u32::try_from(bit).ok()?;
            let oid = self.oid_at_bit(bit_u32)?;
            let name_hash = self.name_hash_at_bit(bit_u32).unwrap_or(0);
            out.push((oid, name_hash));
        }
        Some(out)
    }
}

fn expected_hash_id_u32(format: ObjectFormat) -> u32 {
    match format {
        ObjectFormat::Sha1 => 1,
        ObjectFormat::Sha256 => 2,
    }
}

fn is_strictly_sorted(oids: &[Oid]) -> bool {
    oids.windows(2).all(|w| w[0].as_bytes() < w[1].as_bytes())
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[usize::from(b >> 4)] as char);
        s.push(HEX[usize::from(b & 0x0f)] as char);
    }
    s
}

#[inline]
fn read_u16_be(data: &[u8], at: usize) -> Option<u16> {
    let end = at.checked_add(2)?;
    let s = data.get(at..end)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn read_u32_be(data: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    let s = data.get(at..end)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn read_u64_be(data: &[u8], at: usize) -> Option<u64> {
    let end = at.checked_add(8)?;
    let s = data.get(at..end)?;
    Some(u64::from_be_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idx::{PackIndex, PackIndexEntry};
    use crate::writer::encode_rev;
    use arks_oid::OidKind;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const MAX_RUN: u64 = (1 << 32) - 1;
    const MAX_LIT: u64 = (1 << 31) - 1;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "arks-pack-bitmap-test-{}-{}-{id}",
                std::process::id(),
                tag
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn encode_ewah(bits: &[usize]) -> Vec<u8> {
        let bit_size = bits.iter().max().map_or(0, |m| m + 1);
        encode_ewah_with_len(bits, bit_size)
    }

    fn encode_ewah_with_len(bits: &[usize], bit_size: usize) -> Vec<u8> {
        let nwords = bit_size.div_ceil(64);
        let mut words = vec![0u64; nwords];
        for &b in bits {
            words[b / 64] |= 1u64 << (b % 64);
        }
        let mut buf: Vec<u64> = vec![0];
        let mut rlw = 0usize;
        let run_len = |w: u64| (w >> 1) & MAX_RUN;
        let lits = |w: u64| w >> 33;

        for w in words {
            if w == 0 || w == u64::MAX {
                let bit = u64::from(w != 0);
                let r = buf[rlw];
                if lits(r) == 0 && (run_len(r) == 0 || (r & 1) == bit) && run_len(r) < MAX_RUN {
                    buf[rlw] = (r & !1 & !(MAX_RUN << 1)) | bit | ((run_len(r) + 1) << 1);
                } else {
                    buf.push(bit | (1 << 1));
                    rlw = buf.len() - 1;
                }
            } else {
                let r = buf[rlw];
                if lits(r) < MAX_LIT {
                    buf[rlw] = (r & ((1u64 << 33) - 1)) | ((lits(r) + 1) << 33);
                } else {
                    buf.push(1u64 << 33);
                    rlw = buf.len() - 1;
                }
                buf.push(w);
            }
        }

        let mut out = Vec::with_capacity(12 + buf.len() * 8);
        out.extend_from_slice(&(bit_size as u32).to_be_bytes());
        out.extend_from_slice(&(buf.len() as u32).to_be_bytes());
        for w in &buf {
            out.extend_from_slice(&w.to_be_bytes());
        }
        out.extend_from_slice(&(rlw as u32).to_be_bytes());
        out
    }

    fn oid(kind: OidKind, tag: u8) -> Oid {
        let mut buf = [0u8; 32];
        buf[0] = tag;
        buf[1] = tag.wrapping_mul(17).wrapping_add(3);
        Oid::from_bytes(kind, &buf[..kind.digest_len()]).unwrap()
    }

    struct RawCommitEntry<'a> {
        commit_pos: u32,
        xor_offset: u8,
        flags: u8,
        bits: &'a [usize],
    }

    fn build_bitmap_bytes(
        format: ObjectFormat,
        flags: u16,
        target_checksum: &[u8],
        type_bits: [&[usize]; 4],
        entries: &[RawCommitEntry<'_>],
        hash_cache: Option<&[u32]>,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&BITMAP_MAGIC);
        out.extend_from_slice(&BITMAP_VERSION.to_be_bytes());
        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        out.extend_from_slice(target_checksum);

        for tb in type_bits {
            out.extend_from_slice(&encode_ewah(tb));
        }
        for e in entries {
            out.extend_from_slice(&e.commit_pos.to_be_bytes());
            out.push(e.xor_offset);
            out.push(e.flags);
            out.extend_from_slice(&encode_ewah(e.bits));
        }
        if let Some(hashes) = hash_cache {
            for &h in hashes {
                out.extend_from_slice(&h.to_be_bytes());
            }
        }
        checksum::append_checksum(&mut out, format);
        out
    }

    fn build_midx_bytes_for_test(
        format: ObjectFormat,
        packs: &[&str],
        objects: &[(Oid, u32, u64)],
        ridx: &[u32],
    ) -> Vec<u8> {
        let mut chunks: Vec<([u8; 4], Vec<u8>)> = Vec::new();

        let mut pnam = Vec::new();
        for name in packs {
            pnam.extend_from_slice(name.as_bytes());
            pnam.push(0);
        }
        while pnam.len() % 4 != 0 {
            pnam.push(0);
        }
        chunks.push((*b"PNAM", pnam));

        let mut counts = [0u32; 256];
        for (o, _, _) in objects {
            counts[usize::from(o.as_bytes()[0])] += 1;
        }
        let mut oidf = Vec::with_capacity(1024);
        let mut acc = 0u32;
        for c in counts {
            acc += c;
            oidf.extend_from_slice(&acc.to_be_bytes());
        }
        chunks.push((*b"OIDF", oidf));

        let oidl: Vec<u8> = objects
            .iter()
            .flat_map(|(o, _, _)| o.as_bytes().iter().copied())
            .collect();
        chunks.push((*b"OIDL", oidl));

        let mut ooff = Vec::new();
        for (_, pi, off) in objects {
            ooff.extend_from_slice(&pi.to_be_bytes());
            ooff.extend_from_slice(&(*off as u32).to_be_bytes());
        }
        chunks.push((*b"OOFF", ooff));

        let ridx_bytes: Vec<u8> = ridx.iter().flat_map(|p| p.to_be_bytes()).collect();
        chunks.push((*b"RIDX", ridx_bytes));

        let mut out = Vec::new();
        out.extend_from_slice(b"MIDX");
        out.push(1);
        out.push(match format {
            ObjectFormat::Sha1 => 1,
            ObjectFormat::Sha256 => 2,
        });
        out.push(chunks.len() as u8);
        out.push(0);
        out.extend_from_slice(&(packs.len() as u32).to_be_bytes());

        let mut off = (12 + (chunks.len() + 1) * 12) as u64;
        for (id, body) in &chunks {
            out.extend_from_slice(id);
            out.extend_from_slice(&off.to_be_bytes());
            off += body.len() as u64;
        }
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&off.to_be_bytes());
        for (_, body) in &chunks {
            out.extend_from_slice(body);
        }
        checksum::append_checksum(&mut out, format);
        out
    }

    #[test]
    fn ewah_roundtrip_runs_literals_and_word_aligned_lengths() {
        // Empty bitmap.
        let empty = encode_ewah(&[]);
        let (bs, next) = decode_ewah_at(&empty, 0, 128).unwrap();
        assert_eq!(next, empty.len());
        assert_eq!(bs.count_ones(), 0);

        // Complex mix: run of 0s (128 bits), run of 1s (192 bits), literals, trailing run of 0s, literal.
        let mut expected: Vec<usize> = Vec::new();
        expected.extend(128..320); // 3 full words of 1s after 2 words of 0s
        expected.extend([321, 355, 383]); // literal word
        expected.extend([640, 645, 703]); // gap of 0s then literal
        expected.extend(704..768); // trailing run of 1s
        expected.push(770);
        let encoded = encode_ewah(&expected);
        let (decoded, next) = decode_ewah_at(&encoded, 0, 1024).unwrap();
        assert_eq!(next, encoded.len());
        assert_eq!(decoded.count_ones(), expected.len());
        let actual: Vec<usize> = decoded.iter_ones().collect();
        assert_eq!(actual, expected);

        // Stock-Git word-aligned bit_size (e.g. 64 bits for a 5-object pack).
        let aligned = encode_ewah_with_len(&[0, 2, 4], 64);
        let (decoded, next) = decode_ewah_at(&aligned, 0, 5).unwrap();
        assert_eq!(next, aligned.len());
        assert_eq!(decoded.iter_ones().collect::<Vec<_>>(), vec![0, 2, 4]);
    }

    #[test]
    fn ewah_rejects_malformed_and_oom_attack() {
        // OOM attempt: bit_size = 64, single RLW claiming 0xFFFF_FFFF running words.
        let mut oom = Vec::new();
        oom.extend_from_slice(&64u32.to_be_bytes());
        oom.extend_from_slice(&1u32.to_be_bytes());
        let bad_rlw = (0xFFFF_FFFFu64 << 1) | 1;
        oom.extend_from_slice(&bad_rlw.to_be_bytes());
        oom.extend_from_slice(&0u32.to_be_bytes());
        assert!(matches!(
            decode_ewah_at(&oom, 0, 128),
            Err(PackError::CorruptBitmap(_))
        ));

        // Literal count exceeding buffer.
        let mut bad_lit = Vec::new();
        bad_lit.extend_from_slice(&128u32.to_be_bytes());
        bad_lit.extend_from_slice(&1u32.to_be_bytes());
        bad_lit.extend_from_slice(&(2u64 << 33).to_be_bytes());
        bad_lit.extend_from_slice(&0u32.to_be_bytes());
        assert!(matches!(
            decode_ewah_at(&bad_lit, 0, 128),
            Err(PackError::CorruptBitmap(_))
        ));
    }

    fn raw_entry(commit_pos: u32, xor_offset: u8, flags: u8, bits: &[usize]) -> RawCommitEntry<'_> {
        RawCommitEntry {
            commit_pos,
            xor_offset,
            flags,
            bits,
        }
    }

    fn idx_entry(oid: Oid, crc32: u32, offset: u64) -> PackIndexEntry {
        PackIndexEntry { oid, crc32, offset }
    }

    #[test]
    fn pack_bitmap_xor_chain_resolution_and_failure_guards() {
        let sum = vec![0xaa; 20];
        // Base entry 0: {0, 1, 2}
        // Entry 1 (xor_offset = 1 -> entry 0): delta {2, 3} => resolved {0, 1, 3}
        // Entry 2 (xor_offset = 2 -> entry 0): delta {4} => resolved {0, 1, 2, 4}
        // Entry 3 (xor_offset = 2 -> entry 1): delta {5} => resolved {0, 1, 3, 5}
        // Entry 4 (xor_offset = 3 -> entry 1): delta {1, 6} => resolved {0, 3, 6}
        let entries = [
            raw_entry(0, 0, 0x1, &[0, 1, 2]),
            raw_entry(1, 1, 0, &[2, 3]),
            raw_entry(2, 2, 0, &[4]),
            raw_entry(3, 2, 0, &[5]),
            raw_entry(4, 3, 0, &[1, 6]),
        ];
        let hash_cache = [10u32, 20, 30, 40, 50, 60, 70];
        let bytes = build_bitmap_bytes(
            ObjectFormat::Sha1,
            BITMAP_OPT_FULL_DAG | BITMAP_OPT_HASH_CACHE,
            &sum,
            [&[0, 1, 2, 3, 4], &[5], &[6], &[]],
            &entries,
            Some(&hash_cache),
        );

        let bm = PackBitmap::from_bytes(bytes, ObjectFormat::Sha1, 7).unwrap();
        assert_eq!(bm.entry_count(), 5);
        assert_eq!(bm.checksum(), sum.as_slice());
        assert_eq!(bm.commit_flags(0), Some(0x1));
        assert_eq!(bm.name_hash_at(3), Some(40));
        assert_eq!(bm.name_hash_at(7), None);

        let expected_sets: [(u32, &[usize]); 5] = [
            (0, &[0, 1, 2]),
            (1, &[0, 1, 3]),
            (2, &[0, 1, 2, 4]),
            (3, &[0, 1, 3, 5]),
            (4, &[0, 3, 6]),
        ];
        for (pos, want) in expected_sets {
            let got: Vec<usize> = bm
                .commit_bitmap(pos)
                .unwrap()
                .unwrap()
                .iter_ones()
                .collect();
            assert_eq!(got, want);
        }
        assert_eq!(bm.commit_bitmap(6).unwrap(), None);

        // Underflow XOR offset (entry 0 pointing backwards by 1) fails closed.
        let bad_xor = build_bitmap_bytes(
            ObjectFormat::Sha1,
            BITMAP_OPT_FULL_DAG,
            &sum,
            [&[0], &[], &[], &[]],
            &[raw_entry(0, 1, 0, &[0])],
            None,
        );
        let bad_bm = PackBitmap::from_bytes(bad_xor, ObjectFormat::Sha1, 1).unwrap();
        assert_eq!(
            bad_bm.commit_bitmap(0),
            Err(PackError::CorruptBitmap("xor chain cycle or overflow"))
        );

        // Chain exceeding MAX_XOR_CHAIN fails closed.
        let count = MAX_XOR_CHAIN + 2;
        let commit_bits: Vec<usize> = (0..count).collect();
        let long_entries: Vec<RawCommitEntry<'_>> = (0..count)
            .map(|i| raw_entry(i as u32, u8::from(i != 0), 0, &[]))
            .collect();
        let long_bytes = build_bitmap_bytes(
            ObjectFormat::Sha1,
            BITMAP_OPT_FULL_DAG,
            &sum,
            [&commit_bits, &[], &[], &[]],
            &long_entries,
            None,
        );
        let long_bm = PackBitmap::from_bytes(long_bytes, ObjectFormat::Sha1, count).unwrap();
        assert_eq!(
            long_bm.commit_bitmap((count - 1) as u32),
            Err(PackError::CorruptBitmap("xor chain cycle or overflow"))
        );

        // Unknown header flag rejected fail-closed.
        let bad_flag = build_bitmap_bytes(
            ObjectFormat::Sha1,
            BITMAP_OPT_FULL_DAG | 0x0080,
            &sum,
            [&[0], &[], &[], &[]],
            &[],
            None,
        );
        assert!(matches!(
            PackBitmap::from_bytes(bad_flag, ObjectFormat::Sha1, 1),
            Err(PackError::CorruptBitmap(_))
        ));
    }

    #[test]
    fn rev_index_roundtrip_sha1_and_sha256() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let kind = checksum::oid_kind(format);
            let pack_sum = vec![0x42u8; format.digest_len()];
            // Offsets intentionally opposite of OID sort order.
            let entries = vec![
                idx_entry(oid(kind, 0x10), 1, 300),
                idx_entry(oid(kind, 0x20), 2, 100),
                idx_entry(oid(kind, 0x30), 3, 200),
            ];
            let idx = PackIndex::from_entries(format, entries, pack_sum.clone()).unwrap();
            let rev_bytes = encode_rev(&idx);
            let rev = RevIndexView::from_bytes(rev_bytes.clone(), format).unwrap();
            assert_eq!(rev.len(), 3);
            assert!(!rev.is_empty());
            assert_eq!(rev.pack_checksum(), pack_sum.as_slice());
            // Pack order: offset 100 (idx 1), offset 200 (idx 2), offset 300 (idx 0).
            assert_eq!(rev.idx_pos_at(0), Some(1));
            assert_eq!(rev.idx_pos_at(1), Some(2));
            assert_eq!(rev.idx_pos_at(2), Some(0));
            assert_eq!(rev.idx_pos_at(3), None);

            // Corrupt checksum rejected.
            let mut bad = rev_bytes;
            let last = bad.len() - 1;
            bad[last] ^= 0x01;
            assert!(matches!(
                RevIndexView::from_bytes(bad, format),
                Err(PackError::CorruptBitmap(_))
            ));
        }
    }

    fn verify_reachability_scenarios(format: ObjectFormat, use_midx: bool, write_rev: bool) {
        let kind = checksum::oid_kind(format);
        let tmp = TempDir::new(if use_midx { "midx" } else { "single" });
        let objects_dir = tmp.path.join("objects");
        let pack_dir = objects_dir.join("pack");
        std::fs::create_dir_all(&pack_dir).unwrap();

        // Graph: C0 <- C1 <- C2 (all in pack; C0 and C2 have bitmaps, C1 is unbitmapped).
        // Objects in OID-sorted order (idx_pos):
        //   0: C0 (commit, offset 600), 1: C1 (commit, offset 400), 2: C2 (commit, offset 100),
        //   3: T0 (tree, offset 500),   4: B0 (blob, offset 300),   5: B2 (blob, offset 200).
        // Pack/bit order by offset ascending: [2(C2), 5(B2), 4(B0), 1(C1), 3(T0), 0(C0)].
        let c0 = oid(kind, 0x10);
        let c1 = oid(kind, 0x20);
        let c2 = oid(kind, 0x30);
        let t0 = oid(kind, 0x40);
        let b0 = oid(kind, 0x50);
        let b2 = oid(kind, 0x60);
        let loose_missing = oid(kind, 0x70);

        let name_hashes = [0u32, 0x2222, 0x1111, 0, 0x3333, 0];
        let type_bits: [&[usize]; 4] = [&[0, 3, 5], &[4], &[1, 2], &[]];
        // C0 reaches {C0(5), T0(4), B0(2)}.
        // C2 reaches all 6 objects via XOR with C0: {0, 1, 3} ^ {2, 4, 5}.
        let bm_entries = [
            raw_entry(0, 0, 0x1, &[2, 4, 5]),
            raw_entry(2, 1, 0, &[0, 1, 3]),
        ];

        if use_midx {
            let objects = [
                (c0, 0u32, 600u64),
                (c1, 0, 400),
                (c2, 0, 100),
                (t0, 0, 500),
                (b0, 0, 300),
                (b2, 0, 200),
            ];
            let ridx = [2u32, 5, 4, 1, 3, 0];
            let midx_bytes = build_midx_bytes_for_test(format, &["pack-main.idx"], &objects, &ridx);
            let midx_sum = midx_bytes[midx_bytes.len() - format.digest_len()..].to_vec();
            let midx_hex = encode_hex_lower(&midx_sum);
            std::fs::write(pack_dir.join("pack-main.pack"), b"").unwrap();
            std::fs::write(pack_dir.join("multi-pack-index"), &midx_bytes).unwrap();
            let bm_bytes = build_bitmap_bytes(
                format,
                BITMAP_OPT_FULL_DAG | BITMAP_OPT_HASH_CACHE,
                &midx_sum,
                type_bits,
                &bm_entries,
                Some(&name_hashes),
            );
            std::fs::write(
                pack_dir.join(format!("multi-pack-index-{midx_hex}.bitmap")),
                bm_bytes,
            )
            .unwrap();
        } else {
            let pack_sum = vec![0x99u8; format.digest_len()];
            let pack_hex = encode_hex_lower(&pack_sum);
            let idx = PackIndex::from_entries(
                format,
                vec![
                    idx_entry(c0, 0, 600),
                    idx_entry(c1, 0, 400),
                    idx_entry(c2, 0, 100),
                    idx_entry(t0, 0, 500),
                    idx_entry(b0, 0, 300),
                    idx_entry(b2, 0, 200),
                ],
                pack_sum.clone(),
            )
            .unwrap();
            std::fs::write(pack_dir.join(format!("pack-{pack_hex}.pack")), b"").unwrap();
            std::fs::write(
                pack_dir.join(format!("pack-{pack_hex}.idx")),
                idx.encode().unwrap(),
            )
            .unwrap();
            if write_rev {
                std::fs::write(
                    pack_dir.join(format!("pack-{pack_hex}.rev")),
                    encode_rev(&idx),
                )
                .unwrap();
            }
            let bm_bytes = build_bitmap_bytes(
                format,
                BITMAP_OPT_FULL_DAG | BITMAP_OPT_HASH_CACHE,
                &pack_sum,
                type_bits,
                &bm_entries,
                Some(&name_hashes),
            );
            std::fs::write(pack_dir.join(format!("pack-{pack_hex}.bitmap")), bm_bytes).unwrap();
        }

        let index = BitmapIndex::open(&objects_dir, format).unwrap();
        assert_eq!(index.object_count(), 6);
        assert_eq!(index.bit_pos_of(&c2), Some(0));
        assert_eq!(index.bit_pos_of(&c0), Some(5));
        assert_eq!(index.oid_at_bit(0), Some(c2));
        assert_eq!(index.oid_at_bit(5), Some(c0));
        assert_eq!(index.name_hash_at_bit(1), Some(0x2222));

        let mut parents_of = |oid: &Oid| -> Option<Vec<Oid>> {
            if *oid == c2 {
                Some(vec![c1])
            } else if *oid == c1 {
                Some(vec![c0])
            } else if *oid == c0 {
                Some(vec![])
            } else {
                None
            }
        };

        // Count reachable commits across bitmapped and unbitmapped include/exclude boundaries.
        assert_eq!(
            index.count_reachable_commits(&[c2], &[], &mut parents_of),
            Some(3)
        );
        assert_eq!(
            index.count_reachable_commits(&[c1], &[], &mut parents_of),
            Some(2)
        );
        assert_eq!(
            index.count_reachable_commits(&[c2], &[c0], &mut parents_of),
            Some(2)
        );
        // Unbitmapped exclude commit C1 subtracted from bitmapped C2 -> only C2 remains (1).
        assert_eq!(
            index.count_reachable_commits(&[c2], &[c1], &mut parents_of),
            Some(1)
        );
        // Order-independent pruning when unbitmapped C1 appears before bitmapped C2.
        assert_eq!(
            index.count_reachable_commits(&[c1, c2], &[], &mut parents_of),
            Some(3)
        );
        // Missing object fails closed.
        assert_eq!(
            index.count_reachable_commits(&[loose_missing], &[], &mut parents_of),
            None
        );

        // Collect all reachable objects for C2 \ C0 -> {C2(0), B2(0x2222), C1(0)}.
        let got = index
            .collect_reachable_oids(&[c2], &[c0], true, true, true, true, &mut parents_of)
            .unwrap();
        assert_eq!(got, vec![(c2, 0), (b2, 0x2222), (c1, 0)]);

        // Blobs only from C2 -> {B2(0x2222), B0(0x1111)}.
        let blobs = index
            .collect_reachable_oids(&[c2], &[], false, false, true, false, &mut parents_of)
            .unwrap();
        assert_eq!(blobs, vec![(b2, 0x2222), (b0, 0x1111)]);

        // Unbitmapped include C1 returns None so caller falls back to full object walk.
        assert_eq!(
            index.collect_reachable_oids(&[c1], &[], true, true, true, true, &mut parents_of),
            None
        );

        // Unbitmapped exclude C1 with trees/blobs requested returns None (fail-closed).
        assert_eq!(
            index.collect_reachable_oids(&[c2], &[c1], true, true, true, true, &mut parents_of),
            None
        );
    }

    #[test]
    fn bitmap_index_single_pack_and_midx_sha1_and_sha256() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            verify_reachability_scenarios(format, false, true);
            verify_reachability_scenarios(format, false, false);
            verify_reachability_scenarios(format, true, false);
        }
    }
}
