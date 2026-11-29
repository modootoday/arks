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
use arks_object::ObjectKind;
use arks_oid::Oid;

/// Representation of a reusable entry inside an existing `.pack` buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReusableRepr {
    /// Undeltified base object of `ObjectKind`.
    Full(ObjectKind),
    /// Deltified entry (`OBJ_OFS_DELTA` or `OBJ_REF_DELTA`) referencing `base_oid`.
    Delta { base_oid: Oid },
}

/// Zero-copy slice of one pack entry ready to append via `PackWriter::add_*_precompressed`.
#[derive(Debug, Clone, Copy)]
pub struct ReusablePackEntry<'a> {
    pub oid: Oid,
    pub raw_len: u64,
    pub compressed: &'a [u8],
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
    let (_version, _count) = header::parse_header(&pack_bytes[..HEADER_LEN])?;
    let body_limit = (pack_bytes.len() - hash_len) as u64;

    let mut by_off: Vec<(u64, Oid)> = idx.iter_oid_offsets().map(|(o, off)| (off, o)).collect();
    if by_off.len() != idx.len() {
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
            let data_at = hdr_len + ofs_len;
            if data_at >= slice.len() {
                return Err(PackError::Truncated);
            }
            out.push(ReusablePackEntry {
                oid,
                raw_len: declared,
                compressed: &slice[data_at..],
                repr: ReusableRepr::Delta { base_oid },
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
                repr: ReusableRepr::Delta { base_oid },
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
