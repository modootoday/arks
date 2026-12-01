//! Zero-copy pack entry header scanner for `repack` / `pack-objects` reuse.
//!
//! Primary: <https://git-scm.com/docs/gitformat-pack>
//!
//! Scans an existing `.pack` + `.idx` pair without inflating or deflating any
//! entry payload, yielding raw zlib-compressed slices and delta base OIDs so
//! `repack` can copy already-compressed objects and valid delta chains verbatim.

use super::entry::{
    OBJ_OFS_DELTA, OBJ_REF_DELTA, kind_of_type, read_ofs_offset, read_type_and_size, validate_type,
};
use super::header::{self, HEADER_LEN};
use crate::checksum;
use crate::error::PackError;
use crate::idx::PackIndexView;
use arks_hash::ObjectFormat;
use arks_object::ObjectKind;
use arks_oid::Oid;
use std::fs::File;

/// Prefetch window size (64 KiB) for clustered small-entry header scans.
const FILE_SCAN_WINDOW: usize = 64 * 1024;
/// Maximum byte length of any pack v2 entry header (10B type+size + 32B SHA-256 base OID <= 64B).
const MAX_ENTRY_HEADER_BYTES: usize = 64;
/// Entries larger than this skip window refill and read only their 64-byte header.
const SMALL_ENTRY_PREFETCH_THRESHOLD: u64 = 4096;

/// Representation of a reusable entry inside an existing `.pack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReusableRepr {
    /// Undeltified base object of `ObjectKind`.
    Full(ObjectKind),
    /// Deltified entry (`OBJ_OFS_DELTA` or `OBJ_REF_DELTA`) referencing `base_oid`.
    ///
    /// `base_idx` is populated when an `OBJ_OFS_DELTA` base resolves to an
    /// earlier entry in pack-offset order, enabling single-pass O(N) delta-chain
    /// validation without hash-map lookups. It is `None` for `OBJ_REF_DELTA`
    /// or when the base is not an earlier entry.
    Delta {
        base_oid: Oid,
        base_idx: Option<usize>,
    },
}

/// Zero-copy slice of one pack entry ready to append via `PackWriter::add_*_precompressed`.
#[derive(Debug, Clone, Copy)]
pub struct ReusablePackEntry<'a> {
    pub oid: Oid,
    pub raw_len: u64,
    pub compressed: &'a [u8],
    pub repr: ReusableRepr,
}

/// Header-only metadata for one pack entry scanned via positioned file reads,
/// without loading the entire `.pack` file into memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReusableFileEntry {
    pub oid: Oid,
    /// Pack byte offset of this entry's header.
    pub entry_offset: u64,
    /// Pack byte offset of the raw zlib-compressed payload.
    pub data_offset: u64,
    /// Byte length of the raw zlib-compressed payload.
    pub data_len: u64,
    /// Declared uncompressed payload length (object size or delta stream size).
    pub raw_len: u64,
    pub repr: ReusableRepr,
}

/// Scan every entry in `pack_bytes` using `idx` offsets without inflating zlib streams.
pub fn scan_reusable_entries<'a>(
    pack_bytes: &'a [u8],
    idx: &PackIndexView,
) -> Result<Vec<ReusablePackEntry<'a>>, PackError> {
    let format = idx.format();
    let hash_len = format.digest_len();
    if pack_bytes.len() < HEADER_LEN + hash_len {
        return Err(PackError::Truncated);
    }
    let (_version, count) = header::parse_header(&pack_bytes[..HEADER_LEN])?;
    let body_limit = (pack_bytes.len() - hash_len) as u64;

    let mut by_off: Vec<(u64, Oid)> = idx.iter_oid_offsets().map(|(o, off)| (off, o)).collect();
    if by_off.len() != idx.len() || by_off.len() != count as usize {
        return Err(PackError::CorruptIdx);
    }
    by_off.sort_unstable_by_key(|&(off, _)| off);

    let oid_kind = checksum::oid_kind(format);
    let mut out = Vec::with_capacity(by_off.len());
    for i in 0..by_off.len() {
        let (off, oid) = by_off[i];
        let next_off = if i + 1 < by_off.len() {
            by_off[i + 1].0
        } else {
            body_limit
        };
        if off < HEADER_LEN as u64 || next_off <= off || next_off > body_limit {
            return Err(PackError::Truncated);
        }
        let slice = &pack_bytes[off as usize..next_off as usize];
        let (type_id, declared, hdr_len) = read_type_and_size(slice)?;
        validate_type(type_id)?;

        if type_id == OBJ_OFS_DELTA {
            if hdr_len >= slice.len() {
                return Err(PackError::Truncated);
            }
            let (rel, ofs_len) = read_ofs_offset(&slice[hdr_len..])?;
            if rel == 0 || rel > off {
                return Err(PackError::BadOfsOffset);
            }
            let base_off = off - rel;
            let pos = by_off
                .binary_search_by_key(&base_off, |&(o, _)| o)
                .map_err(|_| PackError::DeltaBaseMissing)?;
            let base_oid = by_off[pos].1;
            let base_idx = (pos < i).then_some(pos);
            let data_at = hdr_len + ofs_len;
            if data_at >= slice.len() {
                return Err(PackError::Truncated);
            }
            out.push(ReusablePackEntry {
                oid,
                raw_len: declared,
                compressed: &slice[data_at..],
                repr: ReusableRepr::Delta { base_oid, base_idx },
            });
        } else if type_id == OBJ_REF_DELTA {
            let oid_end = hdr_len.checked_add(hash_len).ok_or(PackError::Truncated)?;
            if oid_end >= slice.len() {
                return Err(PackError::Truncated);
            }
            let base_oid = Oid::from_bytes(oid_kind, &slice[hdr_len..oid_end])?;
            out.push(ReusablePackEntry {
                oid,
                raw_len: declared,
                compressed: &slice[oid_end..],
                repr: ReusableRepr::Delta {
                    base_oid,
                    base_idx: None,
                },
            });
        } else {
            let kind = kind_of_type(type_id)?;
            if hdr_len >= slice.len() {
                return Err(PackError::Truncated);
            }
            out.push(ReusablePackEntry {
                oid,
                raw_len: declared,
                compressed: &slice[hdr_len..],
                repr: ReusableRepr::Full(kind),
            });
        }
    }
    Ok(out)
}

/// Scan every entry header in `file` via bounded positioned reads without
/// loading the full `.pack` file into RAM.
///
/// Entries are returned in strictly ascending pack-offset order so
/// `ReusableRepr::Delta { base_idx: Some(pos), .. }` always references an
/// earlier element (`pos < i`) in the returned slice.
pub fn scan_reusable_entries_file(
    file: &File,
    pack_len: u64,
    idx: &PackIndexView,
    format: ObjectFormat,
) -> Result<Vec<ReusableFileEntry>, PackError> {
    if idx.format() != format {
        return Err(PackError::OidWidth);
    }
    let hash_len = format.digest_len();
    let min_pack_len = (HEADER_LEN + hash_len) as u64;
    if pack_len < min_pack_len {
        return Err(PackError::Truncated);
    }
    let body_limit = pack_len - hash_len as u64;

    #[cfg(unix)]
    let reader = file;
    #[cfg(not(unix))]
    let mut reader = file.try_clone().map_err(|e| PackError::Io(e.to_string()))?;

    let init_len = body_limit.min(FILE_SCAN_WINDOW as u64) as usize;
    let mut win_buf = vec![0u8; init_len];
    #[cfg(unix)]
    read_exact_at_unix(reader, 0, &mut win_buf)?;
    #[cfg(not(unix))]
    read_exact_at_seek(&mut reader, 0, &mut win_buf)?;
    let (_version, count) = header::parse_header(&win_buf[..HEADER_LEN])?;
    let mut win_start: u64 = 0;
    let mut win_len: usize = init_len;

    let mut by_off: Vec<(u64, Oid)> = idx.iter_oid_offsets().map(|(o, off)| (off, o)).collect();
    if by_off.len() != idx.len() || by_off.len() != count as usize {
        return Err(PackError::CorruptIdx);
    }
    by_off.sort_unstable_by_key(|&(off, _)| off);

    let oid_kind = checksum::oid_kind(format);
    let mut out = Vec::with_capacity(by_off.len());
    let mut hdr_buf = [0u8; MAX_ENTRY_HEADER_BYTES];

    for i in 0..by_off.len() {
        let (off, oid) = by_off[i];
        let next_off = if i + 1 < by_off.len() {
            by_off[i + 1].0
        } else {
            body_limit
        };
        if off < HEADER_LEN as u64 || next_off <= off || next_off > body_limit {
            return Err(PackError::Truncated);
        }
        let entry_len = next_off - off;
        let hdr_need = entry_len.min(MAX_ENTRY_HEADER_BYTES as u64) as usize;
        let win_end = win_start.saturating_add(win_len as u64);

        let slice: &[u8] = if off >= win_start && off.saturating_add(hdr_need as u64) <= win_end {
            let rel_start = (off - win_start) as usize;
            &win_buf[rel_start..rel_start + hdr_need]
        } else if entry_len <= SMALL_ENTRY_PREFETCH_THRESHOLD {
            let want = (body_limit - off).min(FILE_SCAN_WINDOW as u64) as usize;
            win_buf.resize(want, 0);
            #[cfg(unix)]
            read_exact_at_unix(reader, off, &mut win_buf)?;
            #[cfg(not(unix))]
            read_exact_at_seek(&mut reader, off, &mut win_buf)?;
            win_start = off;
            win_len = want;
            &win_buf[..hdr_need]
        } else {
            #[cfg(unix)]
            read_exact_at_unix(reader, off, &mut hdr_buf[..hdr_need])?;
            #[cfg(not(unix))]
            read_exact_at_seek(&mut reader, off, &mut hdr_buf[..hdr_need])?;
            &hdr_buf[..hdr_need]
        };

        let (type_id, declared, hdr_len) = read_type_and_size(slice)?;
        validate_type(type_id)?;

        if type_id == OBJ_OFS_DELTA {
            if hdr_len >= slice.len() {
                return Err(PackError::Truncated);
            }
            let (rel, ofs_len) = read_ofs_offset(&slice[hdr_len..])?;
            if rel == 0 || rel > off {
                return Err(PackError::BadOfsOffset);
            }
            let base_off = off - rel;
            let pos = by_off
                .binary_search_by_key(&base_off, |&(o, _)| o)
                .map_err(|_| PackError::DeltaBaseMissing)?;
            let base_oid = by_off[pos].1;
            let base_idx = (pos < i).then_some(pos);
            let data_at = (hdr_len + ofs_len) as u64;
            if data_at >= entry_len {
                return Err(PackError::Truncated);
            }
            out.push(ReusableFileEntry {
                oid,
                entry_offset: off,
                data_offset: off + data_at,
                data_len: entry_len - data_at,
                raw_len: declared,
                repr: ReusableRepr::Delta { base_oid, base_idx },
            });
        } else if type_id == OBJ_REF_DELTA {
            let oid_end = hdr_len.checked_add(hash_len).ok_or(PackError::Truncated)?;
            if oid_end > slice.len() || (oid_end as u64) >= entry_len {
                return Err(PackError::Truncated);
            }
            let base_oid = Oid::from_bytes(oid_kind, &slice[hdr_len..oid_end])?;
            out.push(ReusableFileEntry {
                oid,
                entry_offset: off,
                data_offset: off + oid_end as u64,
                data_len: entry_len - oid_end as u64,
                raw_len: declared,
                repr: ReusableRepr::Delta {
                    base_oid,
                    base_idx: None,
                },
            });
        } else {
            let kind = kind_of_type(type_id)?;
            if (hdr_len as u64) >= entry_len {
                return Err(PackError::Truncated);
            }
            out.push(ReusableFileEntry {
                oid,
                entry_offset: off,
                data_offset: off + hdr_len as u64,
                data_len: entry_len - hdr_len as u64,
                raw_len: declared,
                repr: ReusableRepr::Full(kind),
            });
        }
    }
    Ok(out)
}

#[cfg(unix)]
fn read_exact_at_unix(file: &File, offset: u64, buf: &mut [u8]) -> Result<(), PackError> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            PackError::Truncated
        } else {
            PackError::Io(e.to_string())
        }
    })
}

#[cfg(not(unix))]
fn read_exact_at_seek(file: &mut File, offset: u64, buf: &mut [u8]) -> Result<(), PackError> {
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| PackError::Io(e.to_string()))?;
    file.read_exact(buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            PackError::Truncated
        } else {
            PackError::Io(e.to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idx::PackIndex;
    use crate::writer::{PackWriter, create_delta};
    use arks_object::RawObject;

    fn make_obj(kind: ObjectKind, payload: &[u8], format: ObjectFormat) -> (Oid, RawObject) {
        let obj = RawObject::new(kind, payload.to_vec());
        let oid = obj.oid(format).unwrap();
        (oid, obj)
    }

    #[test]
    fn file_scanner_matches_slice_scanner_and_populates_base_idx() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            // Include a > 64 KiB incompressible blob so the file scanner exercises
            // both the 64 KiB prefetch window and large-entry header-only reads.
            let mut large = Vec::with_capacity(80 * 1024);
            let mut st: u32 = 0x51a3_c7d1;
            for _ in 0..(80 * 1024) {
                st = st.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                large.push((st >> 24) as u8);
            }
            let mut large_v2 = large.clone();
            large_v2[4096] ^= 0xaa;
            let mut large_v3 = large_v2.clone();
            large_v3[8192] ^= 0x55;
            let mut large_ref = large.clone();
            large_ref[16_384] ^= 0x33;

            let d1 = create_delta(&large, &large_v2, usize::MAX).unwrap();
            let d2 = create_delta(&large_v2, &large_v3, usize::MAX).unwrap();
            let d_ref = create_delta(&large, &large_ref, usize::MAX).unwrap();

            let (oid_small, _) = make_obj(ObjectKind::Commit, b"commit-root", format);
            let (oid_large, _) = make_obj(ObjectKind::Blob, &large, format);
            let (oid_v2, _) = make_obj(ObjectKind::Blob, &large_v2, format);
            let (oid_v3, _) = make_obj(ObjectKind::Blob, &large_v3, format);
            let (oid_ref, _) = make_obj(ObjectKind::Blob, &large_ref, format);
            let (oid_tail, _) = make_obj(ObjectKind::Tree, b"tail-tree", format);

            let mut pw = PackWriter::new(format, 6, Some(1));
            pw.add_full(oid_small, ObjectKind::Commit, b"commit-root")
                .unwrap();
            pw.add_full(oid_large, ObjectKind::Blob, &large).unwrap();
            pw.add_ofs_delta(oid_v2, &oid_large, &d1).unwrap();
            pw.add_ofs_delta(oid_v3, &oid_v2, &d2).unwrap();
            pw.add_ref_delta(oid_ref, &oid_large, &d_ref).unwrap();
            pw.add_full(oid_tail, ObjectKind::Tree, b"tail-tree")
                .unwrap();
            let written = pw.finish();

            let idx_bytes = PackIndex::from_entries(format, written.entries, written.checksum)
                .unwrap()
                .encode()
                .unwrap();
            let view = PackIndexView::from_bytes(idx_bytes, format).unwrap();

            let slice_entries = scan_reusable_entries(&written.pack, &view).unwrap();
            let tmp = std::env::temp_dir().join(format!(
                "arks-reuse-file-scan-{}-{:?}.pack",
                std::process::id(),
                format
            ));
            std::fs::write(&tmp, &written.pack).unwrap();
            let file = File::open(&tmp).unwrap();
            let file_entries =
                scan_reusable_entries_file(&file, written.pack.len() as u64, &view, format)
                    .unwrap();

            assert_eq!(file_entries.len(), slice_entries.len());
            assert_eq!(file_entries.len(), 6);

            // Verify exact parity and that file byte ranges match zero-copy slices.
            for (se, fe) in slice_entries.iter().zip(file_entries.iter()) {
                assert_eq!(fe.oid, se.oid);
                assert_eq!(fe.raw_len, se.raw_len);
                assert_eq!(fe.repr, se.repr);
                let start = fe.data_offset as usize;
                let end = start + fe.data_len as usize;
                assert_eq!(&written.pack[start..end], se.compressed);
            }

            // Single-pass O(N) forward check using `base_idx`.
            assert_eq!(file_entries[0].repr, ReusableRepr::Full(ObjectKind::Commit));
            assert_eq!(file_entries[1].repr, ReusableRepr::Full(ObjectKind::Blob));
            assert_eq!(
                file_entries[2].repr,
                ReusableRepr::Delta {
                    base_oid: oid_large,
                    base_idx: Some(1),
                }
            );
            assert_eq!(
                file_entries[3].repr,
                ReusableRepr::Delta {
                    base_oid: oid_v2,
                    base_idx: Some(2),
                }
            );
            assert_eq!(
                file_entries[4].repr,
                ReusableRepr::Delta {
                    base_oid: oid_large,
                    base_idx: None,
                }
            );
            assert_eq!(file_entries[5].repr, ReusableRepr::Full(ObjectKind::Tree));

            // Mismatched ObjectFormat fails closed.
            let other = match format {
                ObjectFormat::Sha1 => ObjectFormat::Sha256,
                ObjectFormat::Sha256 => ObjectFormat::Sha1,
            };
            assert_eq!(
                scan_reusable_entries_file(&file, written.pack.len() as u64, &view, other),
                Err(PackError::OidWidth)
            );

            let _ = std::fs::remove_file(&tmp);
        }
    }
}
