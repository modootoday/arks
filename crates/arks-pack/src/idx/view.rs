//! Zero-copy pack index v2 view for `O(log(N/256))` OID lookup and prefix search.
//!
//! Primary: <https://git-scm.com/docs/gitformat-pack> (version 2 pack-*.idx).

use super::{IDX_MAGIC, LARGE_OFFSET_MIN, VERSION, read_u32, read_u64};
use crate::checksum;
use crate::error::PackError;
use arks_hash::ObjectFormat;
use arks_oid::Oid;

/// Read-only zero-copy view over a pack index v2 byte buffer.
///
/// Avoids allocating per-entry `Vec<PackIndexEntry>` and skips full-file SHA-1
/// hashing on open so single-object lookups (`log`, `show`, `status`, `diff`)
/// run in `O(log(N/256))` with minimal startup latency and memory.
/// Use [`crate::PackIndex::decode`] when full trailer verification is required
/// (e.g. `fsck`, `verify-pack`).
#[derive(Debug, Clone)]
pub struct PackIndexView {
    bytes: Vec<u8>,
    format: ObjectFormat,
    hash_len: usize,
    fanout: [u32; 256],
    count: usize,
    names_at: usize,
    off_at: usize,
    large_at: usize,
    large_count: usize,
}

impl PackIndexView {
    /// Validate header, fanout monotonicity, and table bounds over raw `.idx` v2 bytes.
    pub fn from_bytes(bytes: Vec<u8>, format: ObjectFormat) -> Result<Self, PackError> {
        let hash_len = format.digest_len();
        if bytes.len() < 8 {
            return Err(PackError::Truncated);
        }
        if bytes[..4] != IDX_MAGIC {
            return Err(PackError::BadIdxMagic);
        }
        let version = read_u32(&bytes, 4)?;
        if version != VERSION {
            return Err(PackError::UnsupportedIdxVersion(version));
        }
        if bytes.len() < 8 + 256 * 4 + hash_len * 2 {
            return Err(PackError::Truncated);
        }

        let mut fanout = [0u32; 256];
        let mut prev = 0u32;
        for (i, slot) in fanout.iter_mut().enumerate() {
            let val = read_u32(&bytes, 8 + i * 4)?;
            if i > 0 && val < prev {
                return Err(PackError::Fanout);
            }
            *slot = val;
            prev = val;
        }
        let count = fanout[255] as usize;
        let names_at: usize = 8 + 256 * 4;
        let names_len = count
            .checked_mul(hash_len)
            .ok_or(PackError::CountOverflow)?;
        let crc_at = names_at
            .checked_add(names_len)
            .ok_or(PackError::CountOverflow)?;
        let crc_len = count.checked_mul(4).ok_or(PackError::CountOverflow)?;
        let off_at = crc_at
            .checked_add(crc_len)
            .ok_or(PackError::CountOverflow)?;
        let off_len = count.checked_mul(4).ok_or(PackError::CountOverflow)?;
        let large_at = off_at
            .checked_add(off_len)
            .ok_or(PackError::CountOverflow)?;
        let trailer = hash_len.checked_mul(2).ok_or(PackError::CountOverflow)?;
        if bytes.len() < large_at.saturating_add(trailer) {
            return Err(PackError::Truncated);
        }
        let pack_sum_at = bytes.len() - trailer;
        let large_bytes = pack_sum_at - large_at;
        if large_bytes % 8 != 0 {
            return Err(PackError::CorruptIdx);
        }
        let large_count = large_bytes / 8;

        Ok(Self {
            bytes,
            format,
            hash_len,
            fanout,
            count,
            names_at,
            off_at,
            large_at,
            large_count,
        })
    }

    pub fn format(&self) -> ObjectFormat {
        self.format
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    fn oid_slice(&self, idx: usize) -> &[u8] {
        let at = self.names_at + idx * self.hash_len;
        &self.bytes[at..at + self.hash_len]
    }

    fn offset_at(&self, idx: usize) -> Option<u64> {
        let raw = read_u32(&self.bytes, self.off_at + idx * 4).ok()?;
        if raw & 0x8000_0000 != 0 {
            let li = (raw & 0x7fff_ffff) as usize;
            if li >= self.large_count {
                return None;
            }
            let off = read_u64(&self.bytes, self.large_at + li * 8).ok()?;
            if off < LARGE_OFFSET_MIN {
                return None;
            }
            Some(off)
        } else {
            Some(u64::from(raw))
        }
    }

    /// Look up the packfile byte offset of `oid` via fanout + binary search.
    pub fn find_offset(&self, oid: &Oid) -> Option<u64> {
        if oid.kind() != checksum::oid_kind(self.format) {
            return None;
        }
        let target = oid.as_bytes();
        if target.len() != self.hash_len || self.count == 0 {
            return None;
        }
        let b0 = usize::from(target[0]);
        let mut lo = if b0 == 0 {
            0
        } else {
            self.fanout[b0 - 1] as usize
        };
        let mut hi = self.fanout[b0] as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.oid_slice(mid).cmp(target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return self.offset_at(mid),
            }
        }
        None
    }

    /// Collect up to `limit` OIDs matching `prefix_hex` (lowercase hex, len >= 2)
    /// via fanout + binary search directly on raw OID bytes (zero hex allocations).
    pub fn find_prefix(&self, prefix_hex: &str, out: &mut Vec<Oid>, limit: usize) {
        if out.len() >= limit || self.count == 0 || prefix_hex.len() < 2 {
            return;
        }
        if prefix_hex.len() > self.hash_len * 2 {
            return;
        }
        let mut lower = [0u8; 32];
        let full_bytes = prefix_hex.len() / 2;
        let raw_hex = prefix_hex.as_bytes();
        for i in 0..full_bytes {
            let Some(hi_n) = hex_nibble(raw_hex[i * 2]) else {
                return;
            };
            let Some(lo_n) = hex_nibble(raw_hex[i * 2 + 1]) else {
                return;
            };
            lower[i] = (hi_n << 4) | lo_n;
        }
        let odd_nibble = if prefix_hex.len() % 2 == 1 {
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
        let hi = self.fanout[b0] as usize;
        if lo >= hi {
            return;
        }
        let key = &lower[..self.hash_len];
        // Binary search lower bound: first index whose OID >= key.
        let mut right = hi;
        while lo < right {
            let mid = lo + (right - lo) / 2;
            if self.oid_slice(mid) < key {
                lo = mid + 1;
            } else {
                right = mid;
            }
        }

        let oid_kind = checksum::oid_kind(self.format);
        let mut idx = lo;
        while idx < hi && out.len() < limit {
            let slice = self.oid_slice(idx);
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

    /// Iterate all OIDs in sorted `.idx` order without decoding the packfile.
    pub fn iter_oids(&self) -> impl Iterator<Item = Oid> + '_ {
        let oid_kind = checksum::oid_kind(self.format);
        (0..self.count).filter_map(move |i| Oid::from_bytes(oid_kind, self.oid_slice(i)).ok())
    }

    /// Iterate all `(oid, pack_offset)` pairs from the `.idx` without decoding the packfile.
    pub fn iter_oid_offsets(&self) -> impl Iterator<Item = (Oid, u64)> + '_ {
        let oid_kind = checksum::oid_kind(self.format);
        (0..self.count).filter_map(move |i| {
            let oid = Oid::from_bytes(oid_kind, self.oid_slice(i)).ok()?;
            let off = self.offset_at(i)?;
            Some((oid, off))
        })
    }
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
