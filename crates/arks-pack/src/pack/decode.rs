//! Pack version 2 decoder.
//!
//! Primary: <https://git-scm.com/docs/gitformat-pack>

use super::entry::{
    OBJ_OFS_DELTA, OBJ_REF_DELTA, inflate_with, kind_of_type, read_ofs_offset, read_type_and_size,
    validate_type,
};
use super::header::{self, HEADER_LEN};
use crate::checksum::{self, checksum_matches};
use crate::delta::apply_delta;
use crate::error::PackError;
use arks_hash::ObjectFormat;
use arks_object::RawObject;
use arks_oid::Oid;
use flate2::Decompress;
use std::collections::HashMap;

/// One pack entry resolved to a canonical object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedObject {
    pub oid: Oid,
    pub object: RawObject,
    /// Offset of this entry's type byte from the start of the pack.
    pub offset: u64,
    /// zlib CRC32 of the packed entry (header, base name or offset, compressed bytes).
    pub crc32: u32,
}

/// Pack version 2 with every entry resolved to a canonical object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPack {
    pub format: ObjectFormat,
    pub objects: Vec<ResolvedObject>,
    /// Trailer digest (hash of all preceding pack bytes).
    pub checksum: Vec<u8>,
}

/// Minimum pack body size before overlapping trailer checksum verification on a worker thread.
const PARALLEL_CHECKSUM_MIN_BYTES: usize = 128 * 1024;
/// Minimum entry count before parallelizing OBJ-004 OID hashing across workers.
const PARALLEL_HASH_MIN_ENTRIES: usize = 256;

impl DecodedPack {
    pub fn decode(bytes: &[u8], format: ObjectFormat) -> Result<Self, PackError> {
        Self::decode_with_external_base(bytes, format, |_| None)
    }

    /// Decode a packfile, resolving thin-pack `OBJ_REF_DELTA` bases missing from
    /// the pack via `resolve_external` (per `git-receive-pack` / `gitformat-pack`).
    pub fn decode_with_external_base<F>(
        bytes: &[u8],
        format: ObjectFormat,
        resolve_external: F,
    ) -> Result<Self, PackError>
    where
        F: FnMut(&Oid) -> Option<RawObject>,
    {
        let (_version, count) = header::parse_header(bytes)?;
        let hash_len = format.digest_len();
        if bytes.len() < HEADER_LEN + hash_len {
            return Err(PackError::Truncated);
        }
        let body_limit = bytes.len() - hash_len;
        if usize::try_from(count).unwrap_or(usize::MAX) > body_limit.saturating_sub(HEADER_LEN) {
            return Err(PackError::Truncated);
        }

        let inflate_all = || -> Result<(Vec<Slot>, Vec<EntryMeta>, bool), PackError> {
            let mut pos = HEADER_LEN;
            let mut slots = Vec::with_capacity(count as usize);
            let mut meta = Vec::with_capacity(count as usize);
            // Strictly ascending pack entry offsets for O(log N) ofs-delta lookup.
            let mut offsets: Vec<u64> = Vec::with_capacity(count as usize);
            // One zlib state for the whole pack — J-CLONE-LOCAL inflate wall.
            let mut inflator = Decompress::new(true);
            let mut has_ref_delta = false;

            for _ in 0..count {
                if pos >= body_limit {
                    return Err(PackError::Truncated);
                }
                let entry_offset = pos as u64;
                let (type_id, declared, hdr_len) = read_type_and_size(&bytes[pos..body_limit])?;
                validate_type(type_id)?;
                if type_id == OBJ_REF_DELTA {
                    has_ref_delta = true;
                }
                pos += hdr_len;
                let slot = read_body(
                    bytes,
                    &mut pos,
                    body_limit,
                    format,
                    type_id,
                    declared,
                    entry_offset,
                    &offsets,
                    &mut inflator,
                )?;
                let crc32 = crc32fast::hash(&bytes[entry_offset as usize..pos]);
                offsets.push(entry_offset);
                meta.push(EntryMeta {
                    offset: entry_offset,
                    crc32,
                });
                slots.push(slot);
            }

            if pos != body_limit {
                return Err(PackError::Trailing);
            }
            Ok((slots, meta, has_ref_delta))
        };

        let (slots, meta, has_ref_delta) = if body_limit >= PARALLEL_CHECKSUM_MIN_BYTES {
            let (inflated, csum_ok) = std::thread::scope(|s| {
                let csum_handle = s
                    .spawn(|| checksum_matches(&bytes[..body_limit], &bytes[body_limit..], format));
                let inflated = inflate_all();
                let csum_ok = csum_handle.join().unwrap_or(false);
                (inflated, csum_ok)
            });
            let res = inflated?;
            if !csum_ok {
                return Err(PackError::PackChecksum);
            }
            res
        } else {
            let res = inflate_all()?;
            if !checksum_matches(&bytes[..body_limit], &bytes[body_limit..], format) {
                return Err(PackError::PackChecksum);
            }
            res
        };

        let objects = resolve_slots(slots, &meta, format, has_ref_delta, resolve_external)?;
        Ok(Self {
            format,
            objects,
            checksum: bytes[body_limit..].to_vec(),
        })
    }

    pub fn find(&self, oid: &Oid) -> Option<&ResolvedObject> {
        self.objects.iter().find(|obj| obj.oid == *oid)
    }
}

struct EntryMeta {
    offset: u64,
    crc32: u32,
}

enum Slot {
    Ready(RawObject),
    /// `base_idx` is the earlier pack slot (ofs-delta bases always precede).
    Ofs {
        base_idx: usize,
        delta: Vec<u8>,
    },
    Ref {
        base: Oid,
        delta: Vec<u8>,
    },
}

#[allow(clippy::too_many_arguments)]
fn read_body(
    bytes: &[u8],
    pos: &mut usize,
    body_limit: usize,
    format: ObjectFormat,
    type_id: u8,
    declared: u64,
    entry_offset: u64,
    offsets: &[u64],
    inflator: &mut Decompress,
) -> Result<Slot, PackError> {
    if type_id == OBJ_OFS_DELTA {
        if *pos >= body_limit {
            return Err(PackError::Truncated);
        }
        let (rel, n) = read_ofs_offset(&bytes[*pos..body_limit])?;
        *pos += n;
        if rel == 0 || rel > entry_offset {
            return Err(PackError::BadOfsOffset);
        }
        let base_offset = entry_offset - rel;
        let base_idx = offsets
            .binary_search(&base_offset)
            .map_err(|_| PackError::BadOfsOffset)?;
        let delta = inflate_declared(bytes, pos, body_limit, declared, inflator)?;
        return Ok(Slot::Ofs { base_idx, delta });
    }
    if type_id == OBJ_REF_DELTA {
        let hash_len = format.digest_len();
        let end = pos.checked_add(hash_len).ok_or(PackError::Truncated)?;
        if end > body_limit {
            return Err(PackError::Truncated);
        }
        let base = Oid::from_bytes(checksum::oid_kind(format), &bytes[*pos..end])?;
        *pos = end;
        let delta = inflate_declared(bytes, pos, body_limit, declared, inflator)?;
        return Ok(Slot::Ref { base, delta });
    }
    let kind = kind_of_type(type_id)?;
    let payload = inflate_declared(bytes, pos, body_limit, declared, inflator)?;
    Ok(Slot::Ready(RawObject::new(kind, payload)))
}

fn inflate_declared(
    bytes: &[u8],
    pos: &mut usize,
    body_limit: usize,
    declared: u64,
    inflator: &mut Decompress,
) -> Result<Vec<u8>, PackError> {
    if *pos > body_limit {
        return Err(PackError::Truncated);
    }
    let expected = usize::try_from(declared).map_err(|_| PackError::SizeOverflow)?;
    let (data, consumed) = inflate_with(inflator, &bytes[*pos..body_limit], expected)?;
    *pos += consumed;
    Ok(data)
}

fn hash_ready_slots(slots: &[Slot], format: ObjectFormat) -> Result<Vec<Oid>, PackError> {
    let n = slots.len();
    let workers = if n >= PARALLEL_HASH_MIN_ENTRIES {
        std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(1)
            .clamp(1, 4)
    } else {
        1
    };
    if workers <= 1 {
        let mut oids = Vec::with_capacity(n);
        for slot in slots {
            let Slot::Ready(obj) = slot else {
                return Err(PackError::DeltaBaseMissing);
            };
            // OBJ-004: every Git object OID uses full collision-detecting SHA-1 / SHA-256.
            oids.push(obj.oid(format)?);
        }
        return Ok(oids);
    }

    let chunk = n.div_ceil(workers);
    let mut parts: Vec<Result<Vec<Oid>, PackError>> = Vec::with_capacity(workers);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for slice in slots.chunks(chunk) {
            handles.push(scope.spawn(move || -> Result<Vec<Oid>, PackError> {
                let mut local = Vec::with_capacity(slice.len());
                for slot in slice {
                    let Slot::Ready(obj) = slot else {
                        return Err(PackError::DeltaBaseMissing);
                    };
                    local.push(obj.oid(format)?);
                }
                Ok(local)
            }));
        }
        for h in handles {
            parts
                .push(h.join().unwrap_or_else(|_| {
                    Err(PackError::Io("pack oid hash worker panicked".into()))
                }));
        }
    });
    let mut oids = Vec::with_capacity(n);
    for part in parts {
        oids.extend(part?);
    }
    Ok(oids)
}

fn resolve_slots<F>(
    mut slots: Vec<Slot>,
    meta: &[EntryMeta],
    format: ObjectFormat,
    has_ref_delta: bool,
    mut resolve_external: F,
) -> Result<Vec<ResolvedObject>, PackError>
where
    F: FnMut(&Oid) -> Option<RawObject>,
{
    let n = slots.len();
    if !has_ref_delta {
        // Non-ref-delta packs (standard ofs-delta packs): resolve all deltas in one
        // forward pass, then compute OBJ-004 OIDs in parallel without a by_oid HashMap.
        for i in 0..n {
            let Slot::Ofs { base_idx, .. } = &slots[i] else {
                continue;
            };
            let base_idx = *base_idx;
            let delta = take_delta(&mut slots[i])?;
            let (kind, base_payload) = match &slots[base_idx] {
                Slot::Ready(obj) => (obj.kind, obj.payload.as_slice()),
                _ => {
                    restore_delta(&mut slots[i], delta);
                    return Err(PackError::DeltaBaseMissing);
                }
            };
            let payload = apply_delta(base_payload, &delta)?;
            slots[i] = Slot::Ready(RawObject::new(kind, payload));
        }
        let oids = hash_ready_slots(&slots, format)?;
        let mut objects = Vec::with_capacity(n);
        for ((slot, oid), m) in slots.into_iter().zip(oids).zip(meta.iter()) {
            let Slot::Ready(object) = slot else {
                return Err(PackError::DeltaBaseMissing);
            };
            objects.push(ResolvedObject {
                oid,
                object,
                offset: m.offset,
                crc32: m.crc32,
            });
        }
        return Ok(objects);
    }

    let mut oids: Vec<Option<Oid>> = vec![None; n];
    let mut by_oid: HashMap<Oid, usize> = HashMap::with_capacity(n);
    let mut external_bases: HashMap<Oid, Option<RawObject>> = HashMap::new();

    for (i, slot) in slots.iter().enumerate() {
        if let Slot::Ready(obj) = slot {
            let oid = obj.oid(format)?;
            record_oid(&mut oids, &mut by_oid, i, oid);
        }
    }

    // Unified multi-pass resolution handles both in-pack REF_DELTA/OFS_DELTA chains
    // and thin packs where an OFS_DELTA chains off an externally-resolved REF_DELTA.
    for _ in 0..n {
        let mut progress = false;
        for i in 0..n {
            if oids[i].is_some() {
                continue;
            }
            match &slots[i] {
                Slot::Ofs { base_idx, .. } => {
                    let base_idx = *base_idx;
                    if oids[base_idx].is_none() {
                        continue;
                    }
                    let delta = take_delta(&mut slots[i])?;
                    let (kind, base_payload) = match &slots[base_idx] {
                        Slot::Ready(obj) => (obj.kind, obj.payload.as_slice()),
                        _ => {
                            restore_delta(&mut slots[i], delta);
                            continue;
                        }
                    };
                    let payload = apply_delta(base_payload, &delta)?;
                    let obj = RawObject::new(kind, payload);
                    let oid = obj.oid(format)?;
                    slots[i] = Slot::Ready(obj);
                    record_oid(&mut oids, &mut by_oid, i, oid);
                    progress = true;
                }
                Slot::Ref { base, .. } => {
                    let base_oid = *base;
                    if let Some(&base_idx) = by_oid.get(&base_oid) {
                        if oids[base_idx].is_none() {
                            continue;
                        }
                        let delta = take_delta(&mut slots[i])?;
                        let (kind, base_payload) = match &slots[base_idx] {
                            Slot::Ready(obj) => (obj.kind, obj.payload.as_slice()),
                            _ => {
                                restore_delta(&mut slots[i], delta);
                                continue;
                            }
                        };
                        let payload = apply_delta(base_payload, &delta)?;
                        let obj = RawObject::new(kind, payload);
                        let oid = obj.oid(format)?;
                        slots[i] = Slot::Ready(obj);
                        record_oid(&mut oids, &mut by_oid, i, oid);
                        progress = true;
                    } else if let Some(ext_obj) = external_bases
                        .entry(base_oid)
                        .or_insert_with(|| resolve_external(&base_oid))
                    {
                        let kind = ext_obj.kind;
                        let delta = take_delta(&mut slots[i])?;
                        let payload = apply_delta(&ext_obj.payload, &delta)?;
                        let obj = RawObject::new(kind, payload);
                        let oid = obj.oid(format)?;
                        slots[i] = Slot::Ready(obj);
                        record_oid(&mut oids, &mut by_oid, i, oid);
                        progress = true;
                    }
                }
                Slot::Ready(_) => {}
            }
        }
        if !progress {
            break;
        }
    }

    if oids.iter().any(Option::is_none) {
        return Err(classify_unresolved(&slots, &oids, &by_oid));
    }

    let mut objects = Vec::with_capacity(n);
    for (i, slot) in slots.into_iter().enumerate() {
        let Slot::Ready(object) = slot else {
            return Err(PackError::DeltaBaseMissing);
        };
        let oid = oids[i].ok_or(PackError::DeltaBaseMissing)?;
        objects.push(ResolvedObject {
            oid,
            object,
            offset: meta[i].offset,
            crc32: meta[i].crc32,
        });
    }
    Ok(objects)
}

fn record_oid(oids: &mut [Option<Oid>], by_oid: &mut HashMap<Oid, usize>, index: usize, oid: Oid) {
    oids[index] = Some(oid);
    by_oid.entry(oid).or_insert(index);
}

fn take_delta(slot: &mut Slot) -> Result<Vec<u8>, PackError> {
    match slot {
        Slot::Ofs { delta, .. } | Slot::Ref { delta, .. } => Ok(std::mem::take(delta)),
        Slot::Ready(_) => Err(PackError::BadDelta("resolver stalled")),
    }
}

fn restore_delta(slot: &mut Slot, bytes: Vec<u8>) {
    match slot {
        Slot::Ofs { delta, .. } | Slot::Ref { delta, .. } => *delta = bytes,
        Slot::Ready(_) => {}
    }
}

fn classify_unresolved(
    slots: &[Slot],
    oids: &[Option<Oid>],
    by_oid: &HashMap<Oid, usize>,
) -> PackError {
    let mut internal = false;
    let mut external = false;
    for (i, slot) in slots.iter().enumerate() {
        if oids[i].is_some() {
            continue;
        }
        match slot {
            Slot::Ofs { .. } => internal = true,
            Slot::Ref { base, .. } => {
                if by_oid.contains_key(base) {
                    internal = true;
                } else {
                    external = true;
                }
            }
            Slot::Ready(_) => external = true,
        }
    }
    if internal && !external {
        PackError::DeltaCycle
    } else {
        PackError::DeltaBaseMissing
    }
}
