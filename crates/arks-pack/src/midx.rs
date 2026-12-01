//! Multi-pack index (`MIDX` v1) reader and verifier.
//!
//! Primary:
//! - <https://git-scm.com/docs/gitformat-pack> (multi-pack-index files)
//! - <https://git-scm.com/docs/gitformat-chunk> (chunk-based table of contents)

use crate::checksum;
use crate::error::PackError;
use arks_hash::ObjectFormat;
use arks_oid::Oid;
use std::cmp::Ordering;
use std::path::Path;

const MIDX_MAGIC: [u8; 4] = *b"MIDX";
const MIDX_VERSION: u8 = 1;
const HEADER_LEN: usize = 12;
const TOC_ROW_LEN: usize = 12;
const FANOUT_ENTRIES: usize = 256;
const FANOUT_LEN: usize = FANOUT_ENTRIES * 4;
const LARGE_OFFSET_BIT: u32 = 0x8000_0000;
const LARGE_OFFSET_MASK: u32 = 0x7fff_ffff;

const CHUNK_PNAM: [u8; 4] = *b"PNAM";
const CHUNK_OIDF: [u8; 4] = *b"OIDF";
const CHUNK_OIDL: [u8; 4] = *b"OIDL";
const CHUNK_OOFF: [u8; 4] = *b"OOFF";
const CHUNK_LOFF: [u8; 4] = *b"LOFF";
const CHUNK_RIDX: [u8; 4] = *b"RIDX";

/// Zero-copy read-only view over a validated Git multi-pack-index (`MIDX` v1) buffer.
#[derive(Debug, Clone)]
pub struct MultiPackIndex {
    bytes: Vec<u8>,
    format: ObjectFormat,
    hash_len: usize,
    pack_names: Vec<String>,
    fanout: [u32; FANOUT_ENTRIES],
    object_count: usize,
    oidl: (usize, usize),
    ooff: (usize, usize),
    loff: Option<(usize, usize)>,
    ridx: Option<(usize, usize)>,
    checksum: Vec<u8>,
}

impl MultiPackIndex {
    /// Parse and strictly validate a `MIDX` v1 file from raw bytes.
    pub fn from_bytes(bytes: Vec<u8>, format: ObjectFormat) -> Result<Self, PackError> {
        let hash_len = format.digest_len();
        let min_len = HEADER_LEN
            .checked_add(hash_len)
            .ok_or(PackError::CorruptMidx("header length overflow"))?;
        if bytes.len() < min_len {
            return Err(PackError::CorruptMidx("midx header truncated"));
        }
        if bytes.get(..4) != Some(&MIDX_MAGIC[..]) {
            return Err(PackError::CorruptMidx("bad midx signature"));
        }
        let version = bytes[4];
        if version != MIDX_VERSION {
            return Err(PackError::CorruptMidx("unsupported midx version"));
        }
        let hash_version = bytes[5];
        if hash_version != expected_hash_version(format) {
            return Err(PackError::CorruptMidx("midx hash version mismatch"));
        }
        let num_chunks = usize::from(bytes[6]);
        if num_chunks < 4 {
            return Err(PackError::CorruptMidx("midx has fewer than 4 chunks"));
        }
        let num_base_files = bytes[7];
        if num_base_files != 0 {
            return Err(PackError::CorruptMidx(
                "incremental midx chains unsupported",
            ));
        }
        let pack_count_u32 =
            read_u32_be(&bytes, 8).ok_or(PackError::CorruptMidx("midx pack count truncated"))?;
        let pack_count = usize::try_from(pack_count_u32).map_err(|_| PackError::CountOverflow)?;

        let body_end = bytes
            .len()
            .checked_sub(hash_len)
            .ok_or(PackError::CorruptMidx("midx trailer truncated"))?;
        let body = bytes
            .get(..body_end)
            .ok_or(PackError::CorruptMidx("midx body out of bounds"))?;
        let trailer = bytes
            .get(body_end..)
            .ok_or(PackError::CorruptMidx("midx trailer out of bounds"))?;
        if !checksum::checksum_matches(body, trailer, format) {
            return Err(PackError::CorruptMidx("midx checksum mismatch"));
        }
        let checksum = trailer.to_vec();

        // Chunk table of contents: (num_chunks + 1) rows of (4-byte ID, 8-byte BE offset).
        let toc_rows = num_chunks
            .checked_add(1)
            .ok_or(PackError::CorruptMidx("chunk count overflow"))?;
        let toc_bytes = toc_rows
            .checked_mul(TOC_ROW_LEN)
            .ok_or(PackError::CorruptMidx("chunk toc size overflow"))?;
        let toc_end = HEADER_LEN
            .checked_add(toc_bytes)
            .ok_or(PackError::CorruptMidx("chunk toc offset overflow"))?;
        if toc_end > body_end {
            return Err(PackError::CorruptMidx("chunk toc truncated"));
        }

        let mut rows: Vec<([u8; 4], usize)> = Vec::with_capacity(toc_rows);
        let mut seen_ids: Vec<[u8; 4]> = Vec::with_capacity(num_chunks);
        let mut prev_off: Option<usize> = None;

        for i in 0..toc_rows {
            let at = HEADER_LEN
                .checked_add(
                    i.checked_mul(TOC_ROW_LEN)
                        .ok_or(PackError::CorruptMidx("toc row offset overflow"))?,
                )
                .ok_or(PackError::CorruptMidx("toc row offset overflow"))?;
            let id_slice = bytes
                .get(at..at + 4)
                .ok_or(PackError::CorruptMidx("chunk id truncated"))?;
            let id = [id_slice[0], id_slice[1], id_slice[2], id_slice[3]];
            let off_u64 = read_u64_be(&bytes, at + 4)
                .ok_or(PackError::CorruptMidx("chunk offset truncated"))?;
            let off = usize::try_from(off_u64)
                .map_err(|_| PackError::CorruptMidx("chunk offset overflow"))?;

            if off < toc_end || off > body_end {
                return Err(PackError::CorruptMidx("chunk offset out of bounds"));
            }
            if let Some(prev) = prev_off {
                if off < prev {
                    return Err(PackError::CorruptMidx("non-monotonic chunk offsets"));
                }
            }
            prev_off = Some(off);

            if i < num_chunks {
                if id == [0; 4] {
                    return Err(PackError::CorruptMidx("premature zero chunk id"));
                }
                if seen_ids.contains(&id) {
                    return Err(PackError::CorruptMidx("duplicate chunk id"));
                }
                seen_ids.push(id);
            } else if id != [0; 4] {
                return Err(PackError::CorruptMidx("missing terminal zero chunk id"));
            }

            rows.push((id, off));
        }

        let mut pnam: Option<(usize, usize)> = None;
        let mut oidf: Option<(usize, usize)> = None;
        let mut oidl: Option<(usize, usize)> = None;
        let mut ooff: Option<(usize, usize)> = None;
        let mut loff: Option<(usize, usize)> = None;
        let mut ridx: Option<(usize, usize)> = None;

        for i in 0..num_chunks {
            let (id, start) = rows[i];
            let (_, end) = rows[i + 1];
            match id {
                CHUNK_PNAM => pnam = Some((start, end)),
                CHUNK_OIDF => oidf = Some((start, end)),
                CHUNK_OIDL => oidl = Some((start, end)),
                CHUNK_OOFF => ooff = Some((start, end)),
                CHUNK_LOFF => loff = Some((start, end)),
                CHUNK_RIDX => ridx = Some((start, end)),
                // Unknown optional chunks (e.g. BTMP) are ignored per gitformat-chunk(5).
                _ => {}
            }
        }

        let pnam_range = pnam.ok_or(PackError::CorruptMidx("missing PNAM chunk"))?;
        let pnam_bytes = bytes
            .get(pnam_range.0..pnam_range.1)
            .ok_or(PackError::CorruptMidx("PNAM chunk out of bounds"))?;
        let pack_names = parse_pnam(pnam_bytes, pack_count)?;

        let oidf_range = oidf.ok_or(PackError::CorruptMidx("missing OIDF chunk"))?;
        let oidf_bytes = bytes
            .get(oidf_range.0..oidf_range.1)
            .ok_or(PackError::CorruptMidx("OIDF chunk out of bounds"))?;
        let fanout = parse_fanout(oidf_bytes)?;
        let object_count =
            usize::try_from(fanout[FANOUT_ENTRIES - 1]).map_err(|_| PackError::CountOverflow)?;

        let oidl_range = oidl.ok_or(PackError::CorruptMidx("missing OIDL chunk"))?;
        let expected_oidl = object_count
            .checked_mul(hash_len)
            .ok_or(PackError::CountOverflow)?;
        if oidl_range.1.saturating_sub(oidl_range.0) != expected_oidl {
            return Err(PackError::CorruptMidx("OIDL chunk length mismatch"));
        }

        let ooff_range = ooff.ok_or(PackError::CorruptMidx("missing OOFF chunk"))?;
        let expected_ooff = object_count
            .checked_mul(8)
            .ok_or(PackError::CountOverflow)?;
        if ooff_range.1.saturating_sub(ooff_range.0) != expected_ooff {
            return Err(PackError::CorruptMidx("OOFF chunk length mismatch"));
        }

        if let Some((start, end)) = loff {
            if end.saturating_sub(start) % 8 != 0 {
                return Err(PackError::CorruptMidx(
                    "LOFF chunk length not divisible by 8",
                ));
            }
        }

        if let Some((start, end)) = ridx {
            let expected_ridx = object_count
                .checked_mul(4)
                .ok_or(PackError::CountOverflow)?;
            if end.saturating_sub(start) != expected_ridx {
                return Err(PackError::CorruptMidx("RIDX chunk length mismatch"));
            }
        }

        Ok(Self {
            bytes,
            format,
            hash_len,
            pack_names,
            fanout,
            object_count,
            oidl: oidl_range,
            ooff: ooff_range,
            loff,
            ridx,
            checksum,
        })
    }

    /// Open and strictly validate a `MIDX` v1 file from disk.
    pub fn open(path: &Path, format: ObjectFormat) -> Result<Self, PackError> {
        let bytes = std::fs::read(path).map_err(|e| PackError::Io(e.to_string()))?;
        Self::from_bytes(bytes, format)
    }

    pub fn format(&self) -> ObjectFormat {
        self.format
    }

    pub fn len(&self) -> usize {
        self.object_count
    }

    pub fn is_empty(&self) -> bool {
        self.object_count == 0
    }

    pub fn pack_names(&self) -> &[String] {
        &self.pack_names
    }

    pub fn checksum(&self) -> &[u8] {
        &self.checksum
    }

    pub fn has_ridx(&self) -> bool {
        self.ridx.is_some()
    }

    #[inline]
    fn oid_slice(&self, idx: usize) -> Option<&[u8]> {
        let oidl = self.bytes.get(self.oidl.0..self.oidl.1)?;
        let at = idx.checked_mul(self.hash_len)?;
        let end = at.checked_add(self.hash_len)?;
        oidl.get(at..end)
    }

    /// Look up the MIDX OID-table position (`0..self.len()`) of `oid` via
    /// `O(log(N/256))` fanout + binary search directly on the `OIDL` byte slice.
    pub fn lookup_pos(&self, oid: &Oid) -> Option<u32> {
        if oid.kind() != checksum::oid_kind(self.format) {
            return None;
        }
        let target = oid.as_bytes();
        if target.len() != self.hash_len || self.object_count == 0 {
            return None;
        }
        let b0 = usize::from(target[0]);
        let mut lo = if b0 == 0 {
            0
        } else {
            self.fanout[b0 - 1] as usize
        };
        let mut hi = self.fanout[b0] as usize;
        if hi > self.object_count || lo > hi {
            return None;
        }
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let candidate = self.oid_slice(mid)?;
            match candidate.cmp(target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return u32::try_from(mid).ok(),
            }
        }
        None
    }

    /// Decode `(pack_id, pack_offset)` from `OOFF` (and `LOFF` when the high bit is set)
    /// for MIDX position `pos`, validating `pack_id < pack_names.len()`.
    pub fn object_location(&self, pos: u32) -> Option<(u32, u64)> {
        let idx = pos as usize;
        if idx >= self.object_count {
            return None;
        }
        let ooff = self.bytes.get(self.ooff.0..self.ooff.1)?;
        let rec_at = idx.checked_mul(8)?;
        let pack_id = read_u32_be(ooff, rec_at)?;
        if (pack_id as usize) >= self.pack_names.len() {
            return None;
        }
        let raw_off = read_u32_be(ooff, rec_at.checked_add(4)?)?;
        let offset = if raw_off & LARGE_OFFSET_BIT != 0 {
            if let Some((loff_start, loff_end)) = self.loff {
                let loff = self.bytes.get(loff_start..loff_end)?;
                let loff_idx = (raw_off & LARGE_OFFSET_MASK) as usize;
                let loff_at = loff_idx.checked_mul(8)?;
                read_u64_be(loff, loff_at)?
            } else {
                // Per gitformat-pack(5), when no LOFF chunk exists, offsets < 2^32 are
                // stored directly as 32-bit unsigned values in OOFF.
                u64::from(raw_off)
            }
        } else {
            u64::from(raw_off)
        };
        Some((pack_id, offset))
    }

    /// Look up `(pack_id, pack_offset)` for `oid`.
    pub fn lookup(&self, oid: &Oid) -> Option<(u32, u64)> {
        let pos = self.lookup_pos(oid)?;
        self.object_location(pos)
    }

    /// Read the OID at MIDX position `pos`.
    pub fn oid_at(&self, pos: u32) -> Option<Oid> {
        let idx = pos as usize;
        if idx >= self.object_count {
            return None;
        }
        let slice = self.oid_slice(idx)?;
        Oid::from_bytes(checksum::oid_kind(self.format), slice).ok()
    }

    /// Map pseudo-pack / bitmap bit position `bit_pos` to its MIDX OID-table position
    /// via the optional `RIDX` chunk.
    pub fn ridx_to_midx(&self, bit_pos: u32) -> Option<u32> {
        let (ridx_start, ridx_end) = self.ridx?;
        let idx = bit_pos as usize;
        if idx >= self.object_count {
            return None;
        }
        let ridx = self.bytes.get(ridx_start..ridx_end)?;
        let at = idx.checked_mul(4)?;
        let midx_pos = read_u32_be(ridx, at)?;
        if (midx_pos as usize) >= self.object_count {
            return None;
        }
        Some(midx_pos)
    }

    /// Collect up to `limit` OIDs matching `prefix_hex` (ASCII hex) via fanout + binary search
    /// directly on the raw `OIDL` byte slice (zero hex allocations).
    pub fn find_prefix(&self, prefix_hex: &str, out: &mut Vec<Oid>, limit: usize) {
        if out.len() >= limit || self.object_count == 0 || prefix_hex.is_empty() {
            return;
        }
        if prefix_hex.len() > self.hash_len * 2 {
            return;
        }
        let raw_hex = prefix_hex.as_bytes();
        let oid_kind = checksum::oid_kind(self.format);

        if raw_hex.len() == 1 {
            let Some(nibble) = hex_nibble(raw_hex[0]) else {
                return;
            };
            let b_lo = usize::from(nibble << 4);
            let b_hi = usize::from((nibble << 4) | 0x0f);
            let lo = if b_lo == 0 {
                0
            } else {
                self.fanout[b_lo - 1] as usize
            };
            let hi = (self.fanout[b_hi] as usize).min(self.object_count);
            for idx in lo..hi {
                if out.len() >= limit {
                    break;
                }
                if let Some(slice) = self.oid_slice(idx) {
                    if (slice[0] >> 4) == nibble {
                        if let Ok(oid) = Oid::from_bytes(oid_kind, slice) {
                            if !out.contains(&oid) {
                                out.push(oid);
                            }
                        }
                    }
                }
            }
            return;
        }

        let mut lower = [0u8; 32];
        let full_bytes = raw_hex.len() / 2;
        for i in 0..full_bytes {
            let Some(hi_n) = hex_nibble(raw_hex[i * 2]) else {
                return;
            };
            let Some(lo_n) = hex_nibble(raw_hex[i * 2 + 1]) else {
                return;
            };
            lower[i] = (hi_n << 4) | lo_n;
        }
        let odd_nibble = if raw_hex.len() % 2 == 1 {
            let Some(hi_n) = hex_nibble(raw_hex[full_bytes * 2]) else {
                return;
            };
            lower[full_bytes] = hi_n << 4;
            Some(hi_n)
        } else {
            None
        };

        let b0 = usize::from(lower[0]);
        let mut lo = if b0 == 0 {
            0
        } else {
            self.fanout[b0 - 1] as usize
        };
        let hi = (self.fanout[b0] as usize).min(self.object_count);
        if lo >= hi {
            return;
        }
        let key = &lower[..self.hash_len];
        let mut right = hi;
        while lo < right {
            let mid = lo + (right - lo) / 2;
            let Some(candidate) = self.oid_slice(mid) else {
                return;
            };
            if candidate < key {
                lo = mid + 1;
            } else {
                right = mid;
            }
        }

        let mut idx = lo;
        while idx < hi && out.len() < limit {
            let Some(slice) = self.oid_slice(idx) else {
                break;
            };
            if slice[..full_bytes] != lower[..full_bytes] {
                break;
            }
            if let Some(hi_n) = odd_nibble {
                if (slice[full_bytes] >> 4) != hi_n {
                    break;
                }
            }
            if let Ok(oid) = Oid::from_bytes(oid_kind, slice) {
                if !out.contains(&oid) {
                    out.push(oid);
                }
            }
            idx += 1;
        }
    }

    /// Iterate all `(oid, pack_id, offset)` records in sorted `OIDL` order.
    pub fn iter_objects(&self) -> impl Iterator<Item = (Oid, u32, u64)> + '_ {
        (0..self.object_count).filter_map(move |i| {
            let pos = u32::try_from(i).ok()?;
            let oid = self.oid_at(pos)?;
            let (pack_id, offset) = self.object_location(pos)?;
            Some((oid, pack_id, offset))
        })
    }

    /// Verify that `OIDL` is strictly sorted, `OIDF` fanout matches `OIDL`,
    /// every `pack_id < pack_count`, every `LOFF` index is in range, and any
    /// `RIDX` chunk is a valid bijection over `0..self.len()`.
    pub fn verify_sorted_and_bounds(&self) -> Result<(), PackError> {
        let ooff = self
            .bytes
            .get(self.ooff.0..self.ooff.1)
            .ok_or(PackError::CorruptMidx("OOFF chunk out of bounds"))?;
        let loff_count = self.loff.map(|(s, e)| e.saturating_sub(s) / 8);

        let mut counts = [0u32; FANOUT_ENTRIES];
        let mut prev_oid: Option<&[u8]> = None;

        for idx in 0..self.object_count {
            let oid = self
                .oid_slice(idx)
                .ok_or(PackError::CorruptMidx("OIDL entry out of bounds"))?;
            if let Some(prev) = prev_oid {
                if prev >= oid {
                    return Err(PackError::CorruptMidx("OIDL is not strictly sorted"));
                }
            }
            prev_oid = Some(oid);

            let bucket = usize::from(oid[0]);
            counts[bucket] = counts[bucket]
                .checked_add(1)
                .ok_or(PackError::CountOverflow)?;

            let rec_at = idx
                .checked_mul(8)
                .ok_or(PackError::CorruptMidx("OOFF index overflow"))?;
            let pack_id = read_u32_be(ooff, rec_at)
                .ok_or(PackError::CorruptMidx("OOFF pack id out of bounds"))?;
            if (pack_id as usize) >= self.pack_names.len() {
                return Err(PackError::CorruptMidx("OOFF pack id out of range"));
            }
            let raw_off = read_u32_be(ooff, rec_at + 4)
                .ok_or(PackError::CorruptMidx("OOFF offset out of bounds"))?;
            if raw_off & LARGE_OFFSET_BIT != 0 {
                if let Some(max_loff) = loff_count {
                    let loff_idx = (raw_off & LARGE_OFFSET_MASK) as usize;
                    if loff_idx >= max_loff {
                        return Err(PackError::CorruptMidx("LOFF index out of range"));
                    }
                }
            }
        }

        let mut acc = 0u32;
        for (i, &c) in counts.iter().enumerate() {
            acc = acc.checked_add(c).ok_or(PackError::CountOverflow)?;
            if self.fanout[i] != acc {
                return Err(PackError::CorruptMidx("OIDF fanout does not match OIDL"));
            }
        }

        if let Some((ridx_start, ridx_end)) = self.ridx {
            let ridx = self
                .bytes
                .get(ridx_start..ridx_end)
                .ok_or(PackError::CorruptMidx("RIDX chunk out of bounds"))?;
            let mut seen = vec![false; self.object_count];
            for bit_pos in 0..self.object_count {
                let at = bit_pos
                    .checked_mul(4)
                    .ok_or(PackError::CorruptMidx("RIDX index overflow"))?;
                let midx_pos = read_u32_be(ridx, at)
                    .ok_or(PackError::CorruptMidx("RIDX entry out of bounds"))?
                    as usize;
                let slot = seen
                    .get_mut(midx_pos)
                    .ok_or(PackError::CorruptMidx("RIDX entry out of range"))?;
                if *slot {
                    return Err(PackError::CorruptMidx("duplicate RIDX entry"));
                }
                *slot = true;
            }
        }

        Ok(())
    }
}

fn expected_hash_version(format: ObjectFormat) -> u8 {
    match format {
        ObjectFormat::Sha1 => 1,
        ObjectFormat::Sha256 => 2,
    }
}

fn parse_pnam(bytes: &[u8], pack_count: usize) -> Result<Vec<String>, PackError> {
    let min_bytes = pack_count
        .checked_mul(2)
        .ok_or(PackError::CorruptMidx("pack count overflow"))?;
    if min_bytes > bytes.len() {
        return Err(PackError::CorruptMidx("PNAM pack count mismatch"));
    }
    let mut pack_names = Vec::with_capacity(pack_count);
    let mut cursor = 0usize;
    while cursor < bytes.len() && pack_names.len() < pack_count {
        let rel_nul = bytes[cursor..]
            .iter()
            .position(|&b| b == 0)
            .ok_or(PackError::CorruptMidx("unterminated pack name in PNAM"))?;
        if rel_nul == 0 {
            return Err(PackError::CorruptMidx("empty pack name in PNAM"));
        }
        let name = std::str::from_utf8(&bytes[cursor..cursor + rel_nul])
            .map_err(|_| PackError::CorruptMidx("non-utf8 pack name in PNAM"))?;
        pack_names.push(name.to_owned());
        cursor = cursor
            .checked_add(rel_nul)
            .and_then(|v| v.checked_add(1))
            .ok_or(PackError::CorruptMidx("PNAM cursor overflow"))?;
    }
    if pack_names.len() != pack_count {
        return Err(PackError::CorruptMidx("PNAM pack count mismatch"));
    }
    if bytes[cursor..].iter().any(|&b| b != 0) {
        return Err(PackError::CorruptMidx("trailing non-NUL data in PNAM"));
    }
    Ok(pack_names)
}

fn parse_fanout(bytes: &[u8]) -> Result<[u32; FANOUT_ENTRIES], PackError> {
    if bytes.len() != FANOUT_LEN {
        return Err(PackError::CorruptMidx("OIDF chunk length must be 1024"));
    }
    let mut fanout = [0u32; FANOUT_ENTRIES];
    let mut prev = 0u32;
    for (i, slot) in fanout.iter_mut().enumerate() {
        let val =
            read_u32_be(bytes, i * 4).ok_or(PackError::CorruptMidx("OIDF entry out of bounds"))?;
        if i > 0 && val < prev {
            return Err(PackError::CorruptMidx("non-monotonic OIDF fanout"));
        }
        *slot = val;
        prev = val;
    }
    Ok(fanout)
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

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_oid::OidKind;

    fn oid_from_byte(kind: OidKind, first: u8, seed: u8) -> Oid {
        let mut raw = [seed; 32];
        raw[0] = first;
        Oid::from_bytes(kind, &raw[..kind.digest_len()]).unwrap()
    }

    fn build_midx_bytes(
        format: ObjectFormat,
        packs: &[&str],
        objects: &[(Oid, u32, u64)],
        ridx: Option<&[u32]>,
        extra_chunks: &[([u8; 4], Vec<u8>)],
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
        chunks.push((CHUNK_PNAM, pnam));

        let mut counts = [0u32; 256];
        for (oid, _, _) in objects {
            counts[usize::from(oid.as_bytes()[0])] += 1;
        }
        let mut oidf = Vec::with_capacity(1024);
        let mut acc = 0u32;
        for c in counts {
            acc += c;
            oidf.extend_from_slice(&acc.to_be_bytes());
        }
        chunks.push((CHUNK_OIDF, oidf));

        let mut oidl = Vec::new();
        for (oid, _, _) in objects {
            oidl.extend_from_slice(oid.as_bytes());
        }
        chunks.push((CHUNK_OIDL, oidl));

        let mut ooff = Vec::new();
        let mut loff = Vec::new();
        let needs_loff = objects
            .iter()
            .any(|(_, _, off)| *off >= u64::from(LARGE_OFFSET_BIT));
        for (_, pi, off) in objects {
            ooff.extend_from_slice(&pi.to_be_bytes());
            if needs_loff && *off >= u64::from(LARGE_OFFSET_BIT) {
                let loff_idx = (loff.len() / 8) as u32;
                loff.extend_from_slice(&off.to_be_bytes());
                ooff.extend_from_slice(&(LARGE_OFFSET_BIT | loff_idx).to_be_bytes());
            } else {
                ooff.extend_from_slice(&(*off as u32).to_be_bytes());
            }
        }
        chunks.push((CHUNK_OOFF, ooff));

        if !loff.is_empty() {
            chunks.push((CHUNK_LOFF, loff));
        }

        if let Some(order) = ridx {
            let mut body = Vec::with_capacity(order.len() * 4);
            for &pos in order {
                body.extend_from_slice(&pos.to_be_bytes());
            }
            chunks.push((CHUNK_RIDX, body));
        }

        for (id, body) in extra_chunks {
            chunks.push((*id, body.clone()));
        }

        let mut out = Vec::new();
        out.extend_from_slice(&MIDX_MAGIC);
        out.push(MIDX_VERSION);
        out.push(expected_hash_version(format));
        out.push(chunks.len() as u8);
        out.push(0); // num_base_files
        out.extend_from_slice(&(packs.len() as u32).to_be_bytes());

        let mut off = (HEADER_LEN + (chunks.len() + 1) * TOC_ROW_LEN) as u64;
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

    fn resign(bytes: &mut Vec<u8>, format: ObjectFormat) {
        let body_len = bytes.len() - format.digest_len();
        bytes.truncate(body_len);
        checksum::append_checksum(bytes, format);
    }

    #[test]
    fn sha1_midx_full_roundtrip_with_loff_ridx_and_prefix() {
        let o0 = oid_from_byte(OidKind::Sha1, 0x00, 0x11);
        let o1 = oid_from_byte(OidKind::Sha1, 0xab, 0x22);
        let o2 = oid_from_byte(OidKind::Sha1, 0xab, 0x33);
        let o3 = oid_from_byte(OidKind::Sha1, 0xff, 0x44);
        let objects = [
            (o0, 0u32, 12u64),
            (o1, 1u32, 0x0000_0001_2345_6789u64),
            (o2, 0u32, 4096u64),
            (o3, 1u32, 0x0000_0002_0000_0010u64),
        ];
        let ridx = [2u32, 0, 3, 1];
        let btmp = (*b"BTMP", vec![0u8; 16]);
        let bytes = build_midx_bytes(
            ObjectFormat::Sha1,
            &["pack-a.idx", "pack-b.idx"],
            &objects,
            Some(&ridx),
            &[btmp],
        );

        let midx = MultiPackIndex::from_bytes(bytes, ObjectFormat::Sha1).unwrap();
        assert_eq!(midx.format(), ObjectFormat::Sha1);
        assert_eq!(midx.len(), 4);
        assert!(!midx.is_empty());
        assert_eq!(midx.pack_names(), &["pack-a.idx", "pack-b.idx"]);
        assert_eq!(midx.checksum().len(), 20);
        assert!(midx.has_ridx());
        midx.verify_sorted_and_bounds().unwrap();

        for (i, &(oid, pi, off)) in objects.iter().enumerate() {
            assert_eq!(midx.lookup_pos(&oid), Some(i as u32));
            assert_eq!(midx.lookup(&oid), Some((pi, off)));
            assert_eq!(midx.object_location(i as u32), Some((pi, off)));
            assert_eq!(midx.oid_at(i as u32), Some(oid));
        }
        assert_eq!(midx.lookup(&oid_from_byte(OidKind::Sha1, 0x55, 0x55)), None);
        assert_eq!(
            midx.lookup(&oid_from_byte(OidKind::Sha256, 0x00, 0x11)),
            None
        );

        for (bit_pos, &expected_midx_pos) in ridx.iter().enumerate() {
            assert_eq!(midx.ridx_to_midx(bit_pos as u32), Some(expected_midx_pos));
        }
        assert_eq!(midx.ridx_to_midx(4), None);

        let collected: Vec<_> = midx.iter_objects().collect();
        assert_eq!(collected, objects);

        // Prefix search: 2-char, 3-char (odd nibble), 1-char, and limit.
        let mut found = Vec::new();
        midx.find_prefix("ab", &mut found, 10);
        assert_eq!(found, vec![o1, o2]);

        let mut found_odd = Vec::new();
        midx.find_prefix("ab2", &mut found_odd, 10);
        assert_eq!(found_odd, vec![o1]);

        let mut found_one = Vec::new();
        midx.find_prefix("a", &mut found_one, 10);
        assert_eq!(found_one, vec![o1, o2]);

        let mut limited = Vec::new();
        midx.find_prefix("ab", &mut limited, 1);
        assert_eq!(limited, vec![o1]);
    }

    #[test]
    fn sha256_midx_roundtrip() {
        let o0 = oid_from_byte(OidKind::Sha256, 0x10, 0x01);
        let o1 = oid_from_byte(OidKind::Sha256, 0xf0, 0x02);
        let objects = [(o0, 0u32, 12u64), (o1, 0u32, 512u64)];
        let bytes = build_midx_bytes(
            ObjectFormat::Sha256,
            &["pack-sha256.idx"],
            &objects,
            Some(&[1, 0]),
            &[],
        );
        let midx = MultiPackIndex::from_bytes(bytes, ObjectFormat::Sha256).unwrap();
        assert_eq!(midx.format(), ObjectFormat::Sha256);
        assert_eq!(midx.checksum().len(), 32);
        assert_eq!(midx.lookup(&o0), Some((0, 12)));
        assert_eq!(midx.lookup(&o1), Some((0, 512)));
        assert_eq!(midx.ridx_to_midx(0), Some(1));
        midx.verify_sorted_and_bounds().unwrap();
    }

    #[test]
    fn rejects_corrupt_checksum_and_truncated_header() {
        let o0 = oid_from_byte(OidKind::Sha1, 0x10, 0x01);
        let mut bytes = build_midx_bytes(
            ObjectFormat::Sha1,
            &["pack-a.idx"],
            &[(o0, 0, 12)],
            None,
            &[],
        );
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        assert!(matches!(
            MultiPackIndex::from_bytes(bytes, ObjectFormat::Sha1),
            Err(PackError::CorruptMidx(_))
        ));

        assert!(matches!(
            MultiPackIndex::from_bytes(b"MIDX\x01".to_vec(), ObjectFormat::Sha1),
            Err(PackError::CorruptMidx(_))
        ));
    }

    #[test]
    fn rejects_incremental_midx_chains_fail_closed() {
        let o0 = oid_from_byte(OidKind::Sha1, 0x10, 0x01);
        let mut bytes = build_midx_bytes(
            ObjectFormat::Sha1,
            &["pack-a.idx"],
            &[(o0, 0, 12)],
            None,
            &[],
        );
        bytes[7] = 1; // num_base_files = 1
        resign(&mut bytes, ObjectFormat::Sha1);
        assert_eq!(
            MultiPackIndex::from_bytes(bytes, ObjectFormat::Sha1).unwrap_err(),
            PackError::CorruptMidx("incremental midx chains unsupported")
        );
    }

    #[test]
    fn rejects_non_monotonic_fanout() {
        let o0 = oid_from_byte(OidKind::Sha1, 0x10, 0x01);
        let mut bytes = build_midx_bytes(
            ObjectFormat::Sha1,
            &["pack-a.idx"],
            &[(o0, 0, 12)],
            None,
            &[],
        );
        // Locate OIDF chunk via TOC row 1 (PNAM is row 0, OIDF is row 1).
        let oidf_off = read_u64_be(&bytes, HEADER_LEN + TOC_ROW_LEN + 4).unwrap() as usize;
        // Set fanout[0] = 2 while fanout[1] = 0 -> non-monotonic.
        bytes[oidf_off..oidf_off + 4].copy_from_slice(&2u32.to_be_bytes());
        resign(&mut bytes, ObjectFormat::Sha1);
        assert!(matches!(
            MultiPackIndex::from_bytes(bytes, ObjectFormat::Sha1),
            Err(PackError::CorruptMidx(_))
        ));
    }

    #[test]
    fn detects_out_of_range_loff_index() {
        let o0 = oid_from_byte(OidKind::Sha1, 0x10, 0x01);
        let mut bytes = build_midx_bytes(
            ObjectFormat::Sha1,
            &["pack-a.idx"],
            &[(o0, 0, 0x0000_0001_0000_0000u64)],
            None,
            &[],
        );
        // Locate OOFF chunk (row 3) and point its LOFF index to 5 (only 1 LOFF entry exists).
        let ooff_off = read_u64_be(&bytes, HEADER_LEN + 3 * TOC_ROW_LEN + 4).unwrap() as usize;
        bytes[ooff_off + 4..ooff_off + 8].copy_from_slice(&(LARGE_OFFSET_BIT | 5).to_be_bytes());
        resign(&mut bytes, ObjectFormat::Sha1);

        let midx = MultiPackIndex::from_bytes(bytes, ObjectFormat::Sha1).unwrap();
        assert_eq!(midx.object_location(0), None);
        assert_eq!(
            midx.verify_sorted_and_bounds(),
            Err(PackError::CorruptMidx("LOFF index out of range"))
        );
    }

    #[test]
    fn rejects_duplicate_chunk_ids() {
        let o0 = oid_from_byte(OidKind::Sha1, 0x10, 0x01);
        let mut bytes = build_midx_bytes(
            ObjectFormat::Sha1,
            &["pack-a.idx"],
            &[(o0, 0, 12)],
            None,
            &[(*b"XTRA", vec![0u8; 8])],
        );
        // Overwrite extra chunk ID (row 4) with PNAM to trigger duplicate chunk detection.
        let row4_at = HEADER_LEN + 4 * TOC_ROW_LEN;
        bytes[row4_at..row4_at + 4].copy_from_slice(&CHUNK_PNAM);
        resign(&mut bytes, ObjectFormat::Sha1);

        assert_eq!(
            MultiPackIndex::from_bytes(bytes, ObjectFormat::Sha1).unwrap_err(),
            PackError::CorruptMidx("duplicate chunk id")
        );
    }

    #[test]
    fn detects_unsorted_oidl_in_verify() {
        let o0 = oid_from_byte(OidKind::Sha1, 0x20, 0x01);
        let o1 = oid_from_byte(OidKind::Sha1, 0x10, 0x02);
        // Manually put o0 > o1 in OIDL while fanout reflects counts.
        let bytes = build_midx_bytes(
            ObjectFormat::Sha1,
            &["pack-a.idx"],
            &[(o0, 0, 12), (o1, 0, 24)],
            None,
            &[],
        );
        let midx = MultiPackIndex::from_bytes(bytes, ObjectFormat::Sha1).unwrap();
        assert_eq!(
            midx.verify_sorted_and_bounds(),
            Err(PackError::CorruptMidx("OIDL is not strictly sorted"))
        );
    }
}
