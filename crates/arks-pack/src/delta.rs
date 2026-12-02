//! Pack delta application.
//!
//! Size encoding and copy/insert instructions follow
//! <https://git-scm.com/docs/gitformat-pack> (deltified representation).
//! A copy size of zero means `0x10000`. Opcode zero is reserved.

use crate::error::PackError;

/// Encode a non-negative integer in the delta size encoding (least significant
/// 7-bit group first). Not the pack offset encoding.
///
pub(crate) fn write_size(buf: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if value == 0 {
            break;
        }
    }
}

pub(crate) fn read_size(data: &[u8], i: &mut usize) -> Result<u64, PackError> {
    let mut size = 0u64;
    let mut shift = 0u32;
    loop {
        if *i >= data.len() {
            return Err(PackError::Truncated);
        }
        let b = data[*i];
        *i += 1;
        if shift >= 64 {
            return Err(PackError::SizeOverflow);
        }
        let bits = u64::from(b & 0x7f);
        let add = bits.checked_shl(shift).ok_or(PackError::SizeOverflow)?;
        size = size.checked_add(add).ok_or(PackError::SizeOverflow)?;
        if b & 0x80 == 0 {
            return Ok(size);
        }
        shift = shift.checked_add(7).ok_or(PackError::SizeOverflow)?;
    }
}

/// Reconstruct a target object from `base` and a zlib-inflated delta.
pub(crate) fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, PackError> {
    let mut i = 0usize;
    let base_size = read_size(delta, &mut i)?;
    let result_size = read_size(delta, &mut i)?;
    if base_size != base.len() as u64 {
        return Err(PackError::BadDelta("base size mismatch"));
    }
    let result_len = usize::try_from(result_size).map_err(|_| PackError::SizeOverflow)?;
    // Cap eager preallocation so malformed/symbolic target-size varints cannot trigger
    // capacity-overflow panics or OOM aborts before copy/insert bounds are validated.
    let initial_cap = result_len
        .min(
            base.len()
                .saturating_add(delta.len())
                .saturating_mul(2)
                .max(64),
        )
        .min(16 * 1024 * 1024);
    let mut out = Vec::with_capacity(initial_cap);

    while i < delta.len() {
        let cmd = delta[i];
        i += 1;
        if cmd == 0 {
            return Err(PackError::BadDelta("reserved opcode"));
        }
        if cmd & 0x80 != 0 {
            let (off, size) = read_copy(delta, &mut i, cmd)?;
            let end = off
                .checked_add(size)
                .ok_or(PackError::BadDelta("copy out of bounds"))?;
            if end > base.len() as u64 {
                return Err(PackError::BadDelta("copy out of bounds"));
            }
            let start = off as usize;
            let end = end as usize;
            push_within(&mut out, result_len, &base[start..end])?;
        } else {
            let n = usize::from(cmd);
            let end = i
                .checked_add(n)
                .ok_or(PackError::BadDelta("truncated instruction"))?;
            if end > delta.len() {
                return Err(PackError::BadDelta("truncated instruction"));
            }
            push_within(&mut out, result_len, &delta[i..end])?;
            i = end;
        }
    }

    if out.len() != result_len {
        return Err(PackError::BadDelta("result size mismatch"));
    }
    Ok(out)
}

#[inline]
fn read_copy(data: &[u8], i: &mut usize, cmd: u8) -> Result<(u64, u64), PackError> {
    let mut pos = *i;
    let need = (cmd & 0x7f).count_ones() as usize;
    if data.len().saturating_sub(pos) < need {
        return Err(PackError::BadDelta("truncated instruction"));
    }
    let mut off = 0u64;
    let mut size = 0u64;
    if cmd & 0x01 != 0 {
        off |= u64::from(data[pos]);
        pos += 1;
    }
    if cmd & 0x02 != 0 {
        off |= u64::from(data[pos]) << 8;
        pos += 1;
    }
    if cmd & 0x04 != 0 {
        off |= u64::from(data[pos]) << 16;
        pos += 1;
    }
    if cmd & 0x08 != 0 {
        off |= u64::from(data[pos]) << 24;
        pos += 1;
    }
    if cmd & 0x10 != 0 {
        size |= u64::from(data[pos]);
        pos += 1;
    }
    if cmd & 0x20 != 0 {
        size |= u64::from(data[pos]) << 8;
        pos += 1;
    }
    if cmd & 0x40 != 0 {
        size |= u64::from(data[pos]) << 16;
        pos += 1;
    }
    *i = pos;
    // gitformat-pack: omitted size bytes default to zero, and size zero means 0x10000.
    if size == 0 {
        size = 0x10000;
    }
    Ok((off, size))
}

fn push_within(out: &mut Vec<u8>, result_len: usize, bytes: &[u8]) -> Result<(), PackError> {
    if out.len().saturating_add(bytes.len()) > result_len {
        return Err(PackError::BadDelta("result size exceeded"));
    }
    out.extend_from_slice(bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_and_insert_hello() {
        let base = b"hello world";
        let mut delta = Vec::new();
        write_size(&mut delta, base.len() as u64);
        write_size(&mut delta, 11);
        // Copy 6 bytes from offset 0 ("hello "), then insert "there".
        delta.extend_from_slice(&[0x90, 6]);
        delta.push(5);
        delta.extend_from_slice(b"there");
        let got = apply_delta(base, &delta).unwrap();
        assert_eq!(got, b"hello there");
    }

    #[test]
    fn omitted_middle_offset_byte_keeps_place() {
        // gitformat-pack: skipping offset2 does not shift offset3 into its place.
        let mut base = vec![0u8; 300];
        base[256] = 0xab;
        base[257] = 0xcd;
        let mut delta = Vec::new();
        write_size(&mut delta, 300);
        write_size(&mut delta, 2);
        // offset = 256 (offset2 only), size = 2 (size1).
        delta.extend_from_slice(&[0x92, 0x01, 0x02]);
        let got = apply_delta(&base, &delta).unwrap();
        assert_eq!(got, [0xab, 0xcd]);
    }

    #[test]
    fn copy_size_zero_means_64k() {
        let base = vec![b'a'; 0x10000];
        let mut delta = Vec::new();
        write_size(&mut delta, 0x10000);
        write_size(&mut delta, 0x10000);
        delta.push(0x80);
        let got = apply_delta(&base, &delta).unwrap();
        assert_eq!(got, base);
    }

    #[test]
    fn refuse_reserved_opcode() {
        let mut delta = Vec::new();
        write_size(&mut delta, 1);
        write_size(&mut delta, 1);
        delta.push(0);
        assert_eq!(
            apply_delta(b"x", &delta),
            Err(PackError::BadDelta("reserved opcode"))
        );
    }

    #[test]
    fn refuse_base_size_mismatch_and_short_result() {
        let mut delta = Vec::new();
        write_size(&mut delta, 2);
        write_size(&mut delta, 1);
        assert_eq!(
            apply_delta(b"x", &delta),
            Err(PackError::BadDelta("base size mismatch"))
        );
        let mut delta = Vec::new();
        write_size(&mut delta, 1);
        write_size(&mut delta, 2);
        delta.push(1);
        delta.push(b'x');
        assert_eq!(
            apply_delta(b"x", &delta),
            Err(PackError::BadDelta("result size mismatch"))
        );
    }

    #[test]
    fn read_copy_all_bit_positions_and_truncation_guards() {
        // All 7 operand bits set: 4 offset bytes + 3 size bytes.
        let args = [0x78u8, 0x56, 0x34, 0x12, 0xef, 0xcd, 0xab];
        let mut i = 0;
        let (off, size) = read_copy(&args, &mut i, 0xff).unwrap();
        assert_eq!(off, 0x1234_5678);
        assert_eq!(size, 0x00ab_cdef);
        assert_eq!(i, 7);

        // Truncated by 1..=7 bytes must return BadDelta("truncated instruction").
        for len in 0..7 {
            let mut pos = 0;
            assert_eq!(
                read_copy(&args[..len], &mut pos, 0xff),
                Err(PackError::BadDelta("truncated instruction"))
            );
            assert_eq!(pos, 0);
        }

        // Each individual offset and size bit maps to the exact byte shift.
        for bit in 0..4u8 {
            let mut pos = 0;
            let (off, size) = read_copy(&[0x5a], &mut pos, 0x80 | (1u8 << bit)).unwrap();
            assert_eq!(off, 0x5au64 << (8 * bit));
            assert_eq!(size, 0x10000);
            assert_eq!(pos, 1);
        }
        for bit in 0..3u8 {
            let mut pos = 0;
            let (off, size) = read_copy(&[0x3c], &mut pos, 0x80 | (1u8 << (4 + bit))).unwrap();
            assert_eq!(off, 0);
            assert_eq!(size, 0x3cu64 << (8 * bit));
            assert_eq!(pos, 1);
        }
    }
}

const BLOCK: usize = 16;
const MAX_CANDIDATES: usize = 64;
const EMPTY_SLOT: u32 = u32::MAX;

#[inline]
fn hash_block16(b: &[u8]) -> u32 {
    let lo = u64::from_le_bytes(b[0..8].try_into().unwrap());
    let hi = u64::from_le_bytes(b[8..16].try_into().unwrap());
    let mut h = lo.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ hi.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 30;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    (h ^ (h >> 32)) as u32
}

#[inline]
fn match_len(a: &[u8], b: &[u8]) -> usize {
    let max = a.len().min(b.len());
    let mut n = 0usize;
    while n + 8 <= max {
        let wa = u64::from_ne_bytes(a[n..n + 8].try_into().unwrap());
        let wb = u64::from_ne_bytes(b[n..n + 8].try_into().unwrap());
        if wa != wb {
            break;
        }
        n += 8;
    }
    while n < max && a[n] == b[n] {
        n += 1;
    }
    n
}

#[inline]
fn push_insert(out: &mut Vec<u8>, lit: &[u8]) {
    for chunk in lit.chunks(0x7f) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
}

#[inline]
fn push_copy(out: &mut Vec<u8>, mut off: usize, mut len: usize) {
    while len > 0 {
        let n = len.min(0x10000);
        let mut cmd = 0x80u8;
        let mut args = [0u8; 7];
        let mut argc = 0usize;
        if off & 0xff != 0 {
            cmd |= 0x01;
            args[argc] = (off & 0xff) as u8;
            argc += 1;
        }
        if (off >> 8) & 0xff != 0 {
            cmd |= 0x02;
            args[argc] = ((off >> 8) & 0xff) as u8;
            argc += 1;
        }
        if (off >> 16) & 0xff != 0 {
            cmd |= 0x04;
            args[argc] = ((off >> 16) & 0xff) as u8;
            argc += 1;
        }
        if (off >> 24) & 0xff != 0 {
            cmd |= 0x08;
            args[argc] = ((off >> 24) & 0xff) as u8;
            argc += 1;
        }
        let size = if n == 0x10000 { 0 } else { n };
        if size & 0xff != 0 {
            cmd |= 0x10;
            args[argc] = (size & 0xff) as u8;
            argc += 1;
        }
        if (size >> 8) & 0xff != 0 {
            cmd |= 0x20;
            args[argc] = ((size >> 8) & 0xff) as u8;
            argc += 1;
        }
        if (size >> 16) & 0xff != 0 {
            cmd |= 0x40;
            args[argc] = ((size >> 16) & 0xff) as u8;
            argc += 1;
        }
        out.push(cmd);
        out.extend_from_slice(&args[..argc]);
        off += n;
        len -= n;
    }
}

#[derive(Clone, Copy)]
struct IndexEntry {
    hash: u32,
    pos: u32,
    next: u32,
}

/// Reusable 16-byte block index over a delta base object.
///
/// Built once per sliding-window base with a flat open-chaining table (two
/// contiguous `Vec` allocations total) and queried across multiple targets.
pub struct DeltaIndex<'a> {
    base: &'a [u8],
    head: Vec<u32>,
    entries: Vec<IndexEntry>,
    mask: usize,
}

impl<'a> DeltaIndex<'a> {
    /// Build a reusable block index over `base`.
    /// Returns `None` if `base` is shorter than 16 bytes or exceeds 4 GiB.
    pub fn build(base: &'a [u8]) -> Option<Self> {
        if base.len() < BLOCK || base.len() > u32::MAX as usize {
            return None;
        }
        let n_blocks = base.len() / BLOCK;
        let buckets = (n_blocks * 2).next_power_of_two().clamp(16, 1 << 20);
        let mask = buckets - 1;
        let mut head = vec![EMPTY_SLOT; buckets];
        let mut bucket_counts = vec![0u8; buckets];
        let mut entries = Vec::with_capacity(n_blocks);

        let mut p = 0usize;
        while p + BLOCK <= base.len() {
            let h = hash_block16(&base[p..p + BLOCK]);
            let slot = (h as usize) & mask;
            if usize::from(bucket_counts[slot]) < MAX_CANDIDATES {
                let idx = entries.len() as u32;
                entries.push(IndexEntry {
                    hash: h,
                    pos: p as u32,
                    next: head[slot],
                });
                head[slot] = idx;
                bucket_counts[slot] = bucket_counts[slot].saturating_add(1);
            }
            p += BLOCK;
        }

        Some(Self {
            base,
            head,
            entries,
            mask,
        })
    }

    /// Length of the indexed base buffer.
    pub fn base_len(&self) -> usize {
        self.base.len()
    }

    /// Encode a gitformat-pack delta turning `self.base` into `target`.
    /// Returns `None` when the delta would not be strictly smaller than `max_size`.
    pub fn create_delta(&self, target: &[u8], max_size: usize) -> Option<Vec<u8>> {
        if max_size <= 2 {
            return None;
        }
        // Lower bound: a delta must emit at least `target.len() - base.len()` literal bytes.
        if target.len() > self.base.len() && target.len() - self.base.len() >= max_size {
            return None;
        }
        let mut out = Vec::with_capacity(max_size.min(target.len() / 2 + 32).min(4096));
        write_size(&mut out, self.base.len() as u64);
        write_size(&mut out, target.len() as u64);
        if out.len() >= max_size {
            return None;
        }

        let base = self.base;
        let mut lit_start = 0usize;
        let mut lit_len = 0usize;
        let mut i = 0usize;

        while i < target.len() {
            let mut best_pos = 0usize;
            let mut best_len = 0usize;
            if i + BLOCK <= target.len() {
                let h = hash_block16(&target[i..i + BLOCK]);
                let mut cur = self.head[(h as usize) & self.mask];
                let t_first8 = u64::from_ne_bytes(target[i..i + 8].try_into().unwrap());
                while cur != EMPTY_SLOT {
                    let e = self.entries[cur as usize];
                    if e.hash == h {
                        let c = e.pos as usize;
                        if u64::from_ne_bytes(base[c..c + 8].try_into().unwrap()) == t_first8 {
                            let n = 8 + match_len(&base[c + 8..], &target[i + 8..]);
                            if n > best_len {
                                best_pos = c;
                                best_len = n;
                                if n >= 4096 || i + n == target.len() || c + n == base.len() {
                                    break;
                                }
                            }
                        }
                    }
                    cur = e.next;
                }
            }
            if best_len < BLOCK {
                if lit_len == 0 {
                    lit_start = i;
                }
                lit_len += 1;
                i += 1;
                // Literal overhead is at least `lit_len + ceil(lit_len / 127)`.
                if out.len() + lit_len >= max_size {
                    return None;
                }
                continue;
            }
            // Grow match backwards over pending literals (zero extra copy).
            let mut c = best_pos;
            let mut n = best_len;
            while c > 0 && lit_len > 0 && target[lit_start + lit_len - 1] == base[c - 1] {
                lit_len -= 1;
                c -= 1;
                n += 1;
            }
            if lit_len > 0 {
                push_insert(&mut out, &target[lit_start..lit_start + lit_len]);
                lit_len = 0;
            }
            push_copy(&mut out, c, n);
            i = i - (best_pos - c) + n;
            if out.len() >= max_size {
                return None;
            }
        }
        if lit_len > 0 {
            push_insert(&mut out, &target[lit_start..lit_start + lit_len]);
        }
        (out.len() < max_size).then_some(out)
    }
}

/// Greedy delta of `target` against `base` (16-byte block index over the
/// base, longest verified match per position). `None` when the delta is
/// not shorter than `max_size` or the base is too large to address.
pub(crate) fn create(base: &[u8], target: &[u8], max_size: usize) -> Option<Vec<u8>> {
    DeltaIndex::build(base)?.create_delta(target, max_size)
}

#[cfg(test)]
mod create_tests {
    use super::*;

    #[test]
    fn delta_round_trips() {
        let base: Vec<u8> = (0..4000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut target = base.clone();
        target[1000] ^= 0x55;
        target.extend_from_slice(b"tail bytes");
        target.splice(2000..2000, b"inserted text".iter().copied());
        let d = create(&base, &target, usize::MAX).expect("delta");
        assert!(d.len() < target.len() / 4);
        assert_eq!(apply_delta(&base, &d).unwrap(), target);
        assert!(create(&base, b"short", 3).is_none());
    }

    #[test]
    fn delta_index_reuses_across_multiple_targets() {
        let base: Vec<u8> = (0..8192u32).map(|i| ((i * 13 + 7) % 251) as u8).collect();
        let idx = DeltaIndex::build(&base).expect("index");
        assert_eq!(idx.base_len(), base.len());
        for step in 0..8usize {
            let mut target = base.clone();
            let pos = step * 900 + 33;
            target[pos..pos + 24].copy_from_slice(b"changed-slice-0123456789");
            let d = idx.create_delta(&target, target.len() / 2).expect("delta");
            assert!(d.len() < 128, "expected compact delta, got {}", d.len());
            assert_eq!(apply_delta(&base, &d).unwrap(), target);
        }
    }

    #[test]
    fn miri_ub_and_delta_slice_bounds_exhaustive() {
        // 1. Zero-length and empty-delta edge cases.
        assert_eq!(apply_delta(&[], &[]), Err(PackError::Truncated));
        assert_eq!(apply_delta(&[], &[0]), Err(PackError::Truncated));
        assert_eq!(apply_delta(&[], &[0, 0]), Ok(Vec::new()));
        assert_eq!(apply_delta(b"abcd", &[4, 0]), Ok(Vec::new()));
        assert_eq!(
            apply_delta(&[], &[0, 3, 3, b'a', b'b', b'c']),
            Ok(b"abc".to_vec())
        );

        // 2. Truncated varints, overflowing varints, and adversarial huge target-size headers.
        assert_eq!(apply_delta(&[], &[0x80]), Err(PackError::Truncated));
        assert_eq!(apply_delta(&[], &[0x80; 11]), Err(PackError::SizeOverflow));
        let mut huge_target = vec![0u8];
        huge_target.extend_from_slice(&[0xff; 9]);
        huge_target.push(0x00);
        assert_eq!(
            apply_delta(&[], &huge_target),
            Err(PackError::BadDelta("result size mismatch"))
        );

        // 3. Exhaustively exercise all 256 opcode byte values (0x00..=0xff).
        let base = b"01234567";
        for cmd in 0u8..=255 {
            if cmd == 0 {
                let d = [base.len() as u8, 1, 0];
                assert_eq!(
                    apply_delta(base, &d),
                    Err(PackError::BadDelta("reserved opcode"))
                );
            } else if cmd & 0x80 == 0 {
                // Insert instruction: exact payload, truncated payload, and result-size overflow.
                let n = usize::from(cmd);
                let mut ok_delta = Vec::with_capacity(n + 4);
                write_size(&mut ok_delta, base.len() as u64);
                write_size(&mut ok_delta, n as u64);
                ok_delta.push(cmd);
                ok_delta.extend(std::iter::repeat_n(cmd, n));
                let out = apply_delta(base, &ok_delta);
                assert_eq!(out, Ok(vec![cmd; n]));

                let truncated = &ok_delta[..ok_delta.len() - 1];
                assert_eq!(
                    apply_delta(base, truncated),
                    Err(PackError::BadDelta("truncated instruction"))
                );

                let mut small_hdr = Vec::with_capacity(n + 4);
                write_size(&mut small_hdr, base.len() as u64);
                write_size(&mut small_hdr, (n - 1) as u64);
                small_hdr.push(cmd);
                small_hdr.extend(std::iter::repeat_n(cmd, n));
                assert_eq!(
                    apply_delta(base, &small_hdr),
                    Err(PackError::BadDelta("result size exceeded"))
                );
            } else {
                // Copy instruction: every flag combination across truncation, valid small operands,
                // and maximum 0xff operands (offset/size overflow boundaries).
                let need = (cmd & 0x7f).count_ones() as usize;
                for trunc in 0..need {
                    let mut d = vec![base.len() as u8, 1, cmd];
                    d.extend(std::iter::repeat_n(1u8, trunc));
                    assert_eq!(
                        apply_delta(base, &d),
                        Err(PackError::BadDelta("truncated instruction"))
                    );
                }

                // Maximum 0xff operand bytes must fail closed with copy out of bounds.
                let mut max_d = vec![base.len() as u8, 1, cmd];
                max_d.extend(std::iter::repeat_n(0xffu8, need));
                assert_eq!(
                    apply_delta(base, &max_d),
                    Err(PackError::BadDelta("copy out of bounds"))
                );

                // Small valid operands (1 for each present operand byte): either valid in-bounds
                // copy whose length matches declared target size or clean out-of-bounds error.
                let mut small_d = vec![base.len() as u8, 1, cmd];
                small_d.extend(std::iter::repeat_n(1u8, need));
                if let Ok(out) = apply_delta(base, &small_d) {
                    assert_eq!(out.len(), 1);
                }
            }
        }

        // 4. Compact Miri-friendly DeltaIndex round-trip exercising create_delta + apply_delta.
        let small_base: Vec<u8> = (0..64u8)
            .map(|i| i.wrapping_mul(11).wrapping_add(3))
            .collect();
        let mut small_target = small_base.clone();
        small_target[20..24].copy_from_slice(b"arks");
        small_target.extend_from_slice(b"tail");
        let idx = DeltaIndex::build(&small_base);
        assert!(idx.is_some());
        if let Some(index) = idx {
            let encoded = index.create_delta(&small_target, usize::MAX);
            assert!(encoded.is_some());
            if let Some(delta_bytes) = encoded {
                assert_eq!(apply_delta(&small_base, &delta_bytes), Ok(small_target));
            }
        }
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(13)]
    fn kani_apply_delta_copy_insert_slice_bounds() {
        let base: [u8; 8] = kani::any();
        let delta: [u8; 12] = kani::any();
        let blen: usize = kani::any();
        let dlen: usize = kani::any();
        kani::assume(blen <= base.len());
        kani::assume(dlen <= delta.len());

        let base_slice = &base[..blen];
        let delta_slice = &delta[..dlen];

        let mut hdr_pos = 0usize;
        let expected_sizes = match read_size(delta_slice, &mut hdr_pos) {
            Ok(src_sz) => read_size(delta_slice, &mut hdr_pos)
                .ok()
                .map(|dst_sz| (src_sz, dst_sz)),
            Err(_) => None,
        };

        if let Ok(out) = apply_delta(base_slice, delta_slice) {
            assert!(expected_sizes.is_some());
            if let Some((src_sz, dst_sz)) = expected_sizes {
                assert_eq!(src_sz, blen as u64);
                assert_eq!(out.len() as u64, dst_sz);
            }
        }
    }
}
