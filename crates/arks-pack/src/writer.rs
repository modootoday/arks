//! Pack version 2 writer with deltas, idx version 1 / 2, `.rev` and `.mtimes`.
//!
//! Primary: <https://git-scm.com/docs/gitformat-pack> (pack entries,
//! `OBJ_OFS_DELTA` / `OBJ_REF_DELTA`, delta instruction format, idx versions 1
//! and 2, reverse index, cruft-pack mtimes).

use crate::checksum;
use crate::delta;
use crate::error::PackError;
use crate::idx::{PackIndex, PackIndexEntry};
use crate::pack::entry::{type_of_kind, write_ofs_offset, write_type_and_size};
use crate::pack::header::HEADER_LEN;
use arks_hash::{ContainerHasher, ObjectFormat};
use arks_object::ObjectKind;
use arks_oid::{Oid, OidHashMap, OidPrefixBuildHasher};
use flate2::{Compress, Compression, FlushCompress, Status};
use std::collections::HashMap;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};

const OBJ_OFS_DELTA: u8 = 6;
const OBJ_REF_DELTA: u8 = 7;

/// Fixed write buffer size for [`StreamingPackWriter`] (256 KiB).
const STREAM_BUF_CAPACITY: usize = 256 * 1024;
/// Chunk size for streaming re-hash in [`StreamingPackWriter::finish_patching_count`].
const REHASH_CHUNK_SIZE: usize = 64 * 1024;
/// Upper bound for retained scratch compression buffer capacity (1 MiB).
const MAX_COMP_SCRATCH_CAP: usize = 1024 * 1024;
/// Cap on initial metadata vector pre-allocation from untrusted/placeholder counts.
const MAX_INITIAL_ENTRY_PREALLOC: usize = 65_536;

/// Reusable zlib compressor for pack entry payloads.
///
/// Reuses one `flate2::Compress` state via `reset()` across many objects so
/// multi-thousand-object repacks avoid repeatedly allocating and zeroing ~256 KiB
/// deflate windows.
pub struct PackCompressor {
    comp: Compress,
}

impl PackCompressor {
    pub fn new(level: Option<u32>) -> Self {
        let lvl = level.map_or(Compression::default(), Compression::new);
        Self {
            comp: Compress::new(lvl, true),
        }
    }

    /// Compress `data` into a newly allocated `Vec<u8>`.
    pub fn compress(&mut self, data: &[u8]) -> Result<Vec<u8>, PackError> {
        let mut out = Vec::with_capacity((data.len() / 2).max(64));
        self.compress_into(data, &mut out)?;
        Ok(out)
    }

    /// Compress `data` into the caller-supplied reusable buffer `out`.
    pub fn compress_into(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), PackError> {
        self.comp.reset();
        out.clear();
        let initial = (data.len() / 2).max(64);
        if out.capacity() < initial {
            out.reserve(initial);
        }
        let mut pos = 0usize;
        loop {
            if out.len() == out.capacity() {
                out.reserve(out.capacity().max(64));
            }
            let in_before = self.comp.total_in();
            let status = self
                .comp
                .compress_vec(&data[pos..], out, FlushCompress::Finish)
                .map_err(|e| PackError::Zlib(e.to_string()))?;
            pos += (self.comp.total_in() - in_before) as usize;
            match status {
                Status::StreamEnd => return Ok(()),
                Status::Ok | Status::BufError => {
                    if out.len() == out.capacity() {
                        out.reserve(out.capacity().max(256));
                    }
                }
            }
        }
    }
}

/// In-memory pack builder: entries are appended in order, then [`finish`].
///
/// [`finish`]: PackWriter::finish
pub struct PackWriter {
    format: ObjectFormat,
    comp: PackCompressor,
    buf: Vec<u8>,
    entries: Vec<PackIndexEntry>,
    offsets: OidHashMap<u64>,
}

/// A finished pack: bytes, idx entries in pack order, and the trailer.
pub struct WrittenPack {
    pub pack: Vec<u8>,
    pub entries: Vec<PackIndexEntry>,
    pub checksum: Vec<u8>,
}

/// A finished streaming pack: underlying writer sink, idx entries in pack
/// order, trailer checksum, and total pack bytes written.
pub struct StreamedPack<W> {
    pub writer: W,
    pub entries: Vec<PackIndexEntry>,
    pub checksum: Vec<u8>,
    pub bytes_written: u64,
}

impl PackWriter {
    /// `count` objects will follow; `level` is the zlib level (0..=9, or
    /// `None` for the zlib default).
    pub fn new(format: ObjectFormat, count: u32, level: Option<u32>) -> Self {
        Self::with_capacity(format, count, level, 0)
    }

    /// Like [`Self::new`], pre-sizing the output buffer for `byte_hint` bytes.
    pub fn with_capacity(
        format: ObjectFormat,
        count: u32,
        level: Option<u32>,
        byte_hint: usize,
    ) -> Self {
        let cap = byte_hint.max(HEADER_LEN);
        let mut buf = Vec::with_capacity(cap);
        crate::pack::header::write_header(&mut buf, count);
        let n = count as usize;
        Self {
            format,
            comp: PackCompressor::new(level),
            buf,
            entries: Vec::with_capacity(n),
            offsets: OidHashMap::with_capacity_and_hasher(n, OidPrefixBuildHasher),
        }
    }

    /// Current byte length (the next entry's offset).
    pub fn len(&self) -> u64 {
        self.buf.len() as u64
    }

    /// Whether no entry was written yet (only the header).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Offset of an entry already written.
    pub fn offset_of(&self, oid: &Oid) -> Option<u64> {
        self.offsets.get(oid).copied()
    }

    fn record(&mut self, oid: Oid, start: usize) {
        let crc32 = crc32fast::hash(&self.buf[start..]);
        self.offsets.insert(oid, start as u64);
        self.entries.push(PackIndexEntry {
            oid,
            crc32,
            offset: start as u64,
        });
    }

    /// Append a whole (undeltified) object.
    pub fn add_full(
        &mut self,
        oid: Oid,
        kind: ObjectKind,
        payload: &[u8],
    ) -> Result<(), PackError> {
        let z = self.comp.compress(payload)?;
        self.add_full_precompressed(oid, kind, payload.len() as u64, &z)
    }

    /// Append a whole object whose payload was already zlib-compressed.
    pub fn add_full_precompressed(
        &mut self,
        oid: Oid,
        kind: ObjectKind,
        raw_len: u64,
        compressed: &[u8],
    ) -> Result<(), PackError> {
        let start = self.buf.len();
        write_type_and_size(&mut self.buf, type_of_kind(kind), raw_len);
        self.buf.extend_from_slice(compressed);
        self.record(oid, start);
        Ok(())
    }

    /// Append a delta against a base written earlier in this pack.
    pub fn add_ofs_delta(&mut self, oid: Oid, base: &Oid, delta: &[u8]) -> Result<(), PackError> {
        let z = self.comp.compress(delta)?;
        self.add_ofs_delta_precompressed(oid, base, delta.len() as u64, &z)
    }

    /// Append a pre-compressed `OBJ_OFS_DELTA` against a base written earlier in this pack.
    pub fn add_ofs_delta_precompressed(
        &mut self,
        oid: Oid,
        base: &Oid,
        delta_len: u64,
        compressed: &[u8],
    ) -> Result<(), PackError> {
        let base_off = self.offset_of(base).ok_or(PackError::BadOfsOffset)?;
        let start = self.buf.len();
        write_type_and_size(&mut self.buf, OBJ_OFS_DELTA, delta_len);
        write_ofs_offset(&mut self.buf, start as u64 - base_off)?;
        self.buf.extend_from_slice(compressed);
        self.record(oid, start);
        Ok(())
    }

    /// Append a delta against a base named by object id (in this pack or,
    /// for a thin pack, outside it).
    pub fn add_ref_delta(&mut self, oid: Oid, base: &Oid, delta: &[u8]) -> Result<(), PackError> {
        let z = self.comp.compress(delta)?;
        self.add_ref_delta_precompressed(oid, base, delta.len() as u64, &z)
    }

    /// Append a pre-compressed `OBJ_REF_DELTA`.
    pub fn add_ref_delta_precompressed(
        &mut self,
        oid: Oid,
        base: &Oid,
        delta_len: u64,
        compressed: &[u8],
    ) -> Result<(), PackError> {
        let start = self.buf.len();
        write_type_and_size(&mut self.buf, OBJ_REF_DELTA, delta_len);
        self.buf.extend_from_slice(base.as_bytes());
        self.buf.extend_from_slice(compressed);
        self.record(oid, start);
        Ok(())
    }

    /// Set the header's object count to the entries written, then append
    /// the trailer checksum.
    pub fn finish(mut self) -> WrittenPack {
        let n = (self.entries.len() as u32).to_be_bytes();
        self.buf[8..12].copy_from_slice(&n);
        checksum::append_checksum(&mut self.buf, self.format);
        let n = self.format.digest_len();
        let checksum = self.buf[self.buf.len() - n..].to_vec();
        WrittenPack {
            pack: self.buf,
            entries: self.entries,
            checksum,
        }
    }
}

/// Bounded-memory streaming pack version 2 writer.
///
/// Streams pack headers and compressed entry bytes directly through a fixed
/// 256 KiB [`BufWriter`] while updating an incremental [`ContainerHasher`] and
/// per-entry `crc32fast::Hasher` without buffering the whole pack in RAM.
pub struct StreamingPackWriter<W: Write> {
    writer: BufWriter<W>,
    format: ObjectFormat,
    declared_count: u32,
    hasher: ContainerHasher,
    comp: PackCompressor,
    hdr_scratch: Vec<u8>,
    comp_scratch: Vec<u8>,
    bytes_written: u64,
    entries: Vec<PackIndexEntry>,
    offsets: OidHashMap<u64>,
}

impl<W: Write> StreamingPackWriter<W> {
    /// Start a streaming pack version 2 with `count` declared entries.
    ///
    /// Writes and hashes the 12-byte `PACK\0\0\0\2<count>` header immediately.
    pub fn new(
        inner: W,
        format: ObjectFormat,
        count: u32,
        level: Option<u32>,
    ) -> Result<Self, PackError> {
        let mut writer = BufWriter::with_capacity(STREAM_BUF_CAPACITY, inner);
        let mut hasher = ContainerHasher::new(format);
        let mut hdr_scratch = Vec::with_capacity(64);
        crate::pack::header::write_header(&mut hdr_scratch, count);
        writer
            .write_all(&hdr_scratch)
            .map_err(|e| PackError::Io(e.to_string()))?;
        hasher.update(&hdr_scratch);
        hdr_scratch.clear();
        let prealloc = (count as usize).min(MAX_INITIAL_ENTRY_PREALLOC);
        Ok(Self {
            writer,
            format,
            declared_count: count,
            hasher,
            comp: PackCompressor::new(level),
            hdr_scratch,
            comp_scratch: Vec::new(),
            bytes_written: HEADER_LEN as u64,
            entries: Vec::with_capacity(prealloc),
            offsets: OidHashMap::with_capacity_and_hasher(prealloc, OidPrefixBuildHasher),
        })
    }

    /// Total pack bytes emitted so far (header + entries written so far).
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// Number of entries written so far.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Byte offset of an entry already written to this pack.
    pub fn offset_of(&self, oid: &Oid) -> Option<u64> {
        self.offsets.get(oid).copied()
    }

    fn emit_entry(&mut self, oid: Oid, compressed: &[u8]) -> Result<u64, PackError> {
        if self.entries.len() >= u32::MAX as usize {
            return Err(PackError::CountOverflow);
        }
        let start = self.bytes_written;
        let mut crc = crc32fast::Hasher::new();
        crc.update(&self.hdr_scratch);
        crc.update(compressed);
        let crc32 = crc.finalize();

        self.writer
            .write_all(&self.hdr_scratch)
            .map_err(|e| PackError::Io(e.to_string()))?;
        self.writer
            .write_all(compressed)
            .map_err(|e| PackError::Io(e.to_string()))?;
        self.hasher.update(&self.hdr_scratch);
        self.hasher.update(compressed);

        let entry_len = (self.hdr_scratch.len() as u64)
            .checked_add(compressed.len() as u64)
            .ok_or(PackError::OffsetOverflow)?;
        self.bytes_written = self
            .bytes_written
            .checked_add(entry_len)
            .ok_or(PackError::OffsetOverflow)?;
        self.offsets.insert(oid, start);
        self.entries.push(PackIndexEntry {
            oid,
            crc32,
            offset: start,
        });
        Ok(start)
    }

    /// Append a whole (undeltified) object, compressing its payload.
    pub fn add_full(
        &mut self,
        oid: Oid,
        kind: ObjectKind,
        payload: &[u8],
    ) -> Result<u64, PackError> {
        let mut scratch = std::mem::take(&mut self.comp_scratch);
        let res = match self.comp.compress_into(payload, &mut scratch) {
            Ok(()) => self.add_full_precompressed(oid, kind, payload.len(), &scratch),
            Err(e) => Err(e),
        };
        if scratch.capacity() <= MAX_COMP_SCRATCH_CAP {
            scratch.clear();
            self.comp_scratch = scratch;
        }
        res
    }

    /// Append a whole (undeltified) object whose payload is already zlib-compressed.
    pub fn add_full_precompressed(
        &mut self,
        oid: Oid,
        kind: ObjectKind,
        uncompressed_len: usize,
        compressed: &[u8],
    ) -> Result<u64, PackError> {
        self.hdr_scratch.clear();
        write_type_and_size(
            &mut self.hdr_scratch,
            type_of_kind(kind),
            uncompressed_len as u64,
        );
        self.emit_entry(oid, compressed)
    }

    /// Append an `OBJ_OFS_DELTA` against an earlier entry at `base_offset`.
    pub fn add_ofs_delta(
        &mut self,
        oid: Oid,
        base_offset: u64,
        delta: &[u8],
    ) -> Result<u64, PackError> {
        if base_offset < HEADER_LEN as u64 || base_offset >= self.bytes_written {
            return Err(PackError::BadOfsOffset);
        }
        let mut scratch = std::mem::take(&mut self.comp_scratch);
        let res = match self.comp.compress_into(delta, &mut scratch) {
            Ok(()) => self.add_ofs_delta_precompressed(oid, base_offset, delta.len(), &scratch),
            Err(e) => Err(e),
        };
        if scratch.capacity() <= MAX_COMP_SCRATCH_CAP {
            scratch.clear();
            self.comp_scratch = scratch;
        }
        res
    }

    /// Append a pre-compressed `OBJ_OFS_DELTA` against an earlier entry at `base_offset`.
    pub fn add_ofs_delta_precompressed(
        &mut self,
        oid: Oid,
        base_offset: u64,
        uncompressed_len: usize,
        compressed: &[u8],
    ) -> Result<u64, PackError> {
        let start = self.bytes_written;
        if base_offset < HEADER_LEN as u64 || base_offset >= start {
            return Err(PackError::BadOfsOffset);
        }
        let rel = start - base_offset;
        self.hdr_scratch.clear();
        write_type_and_size(
            &mut self.hdr_scratch,
            OBJ_OFS_DELTA,
            uncompressed_len as u64,
        );
        write_ofs_offset(&mut self.hdr_scratch, rel)?;
        self.emit_entry(oid, compressed)
    }

    /// Append an `OBJ_REF_DELTA` against a base named by `base_oid`.
    pub fn add_ref_delta(
        &mut self,
        oid: Oid,
        base_oid: Oid,
        delta: &[u8],
    ) -> Result<u64, PackError> {
        if base_oid.kind() != checksum::oid_kind(self.format) {
            return Err(PackError::OidWidth);
        }
        let mut scratch = std::mem::take(&mut self.comp_scratch);
        let res = match self.comp.compress_into(delta, &mut scratch) {
            Ok(()) => self.add_ref_delta_precompressed(oid, base_oid, delta.len(), &scratch),
            Err(e) => Err(e),
        };
        if scratch.capacity() <= MAX_COMP_SCRATCH_CAP {
            scratch.clear();
            self.comp_scratch = scratch;
        }
        res
    }

    /// Append a pre-compressed `OBJ_REF_DELTA` against a base named by `base_oid`.
    pub fn add_ref_delta_precompressed(
        &mut self,
        oid: Oid,
        base_oid: Oid,
        uncompressed_len: usize,
        compressed: &[u8],
    ) -> Result<u64, PackError> {
        if base_oid.kind() != checksum::oid_kind(self.format) {
            return Err(PackError::OidWidth);
        }
        self.hdr_scratch.clear();
        write_type_and_size(
            &mut self.hdr_scratch,
            OBJ_REF_DELTA,
            uncompressed_len as u64,
        );
        self.hdr_scratch.extend_from_slice(base_oid.as_bytes());
        self.emit_entry(oid, compressed)
    }

    /// Finalize the pack on any (possibly non-seekable) sink.
    ///
    /// Verifies that the number of entries written equals the declared header
    /// count, writes the incremental container trailer checksum, and flushes.
    pub fn finish(mut self) -> Result<StreamedPack<W>, PackError> {
        let actual = u32::try_from(self.entries.len()).map_err(|_| PackError::CountOverflow)?;
        if actual != self.declared_count {
            return Err(PackError::CountMismatch {
                declared: self.declared_count,
                actual,
            });
        }
        let checksum = self.hasher.finalize().as_bytes().to_vec();
        self.writer
            .write_all(&checksum)
            .map_err(|e| PackError::Io(e.to_string()))?;
        self.writer
            .flush()
            .map_err(|e| PackError::Io(e.to_string()))?;
        let bytes_written = self
            .bytes_written
            .checked_add(checksum.len() as u64)
            .ok_or(PackError::OffsetOverflow)?;
        let writer = self
            .writer
            .into_inner()
            .map_err(|e| PackError::Io(e.into_error().to_string()))?;
        Ok(StreamedPack {
            writer,
            entries: self.entries,
            checksum,
            bytes_written,
        })
    }

    /// Finalize the pack on a seekable read/write sink, patching the header
    /// object count at offset 8 and streaming a 64 KiB re-hash when the actual
    /// entry count differs from the declared count.
    pub fn finish_patching_count(mut self) -> Result<StreamedPack<W>, PackError>
    where
        W: Read + Seek,
    {
        let actual = u32::try_from(self.entries.len()).map_err(|_| PackError::CountOverflow)?;
        if actual == self.declared_count {
            return self.finish();
        }
        self.writer
            .flush()
            .map_err(|e| PackError::Io(e.to_string()))?;
        let mut inner = self
            .writer
            .into_inner()
            .map_err(|e| PackError::Io(e.into_error().to_string()))?;
        inner
            .seek(SeekFrom::Start(8))
            .map_err(|e| PackError::Io(e.to_string()))?;
        inner
            .write_all(&actual.to_be_bytes())
            .map_err(|e| PackError::Io(e.to_string()))?;
        inner
            .seek(SeekFrom::Start(0))
            .map_err(|e| PackError::Io(e.to_string()))?;

        let mut hasher = ContainerHasher::new(self.format);
        let mut buf = vec![0u8; REHASH_CHUNK_SIZE];
        let mut remaining = self.bytes_written;
        while remaining > 0 {
            let want = (remaining.min(buf.len() as u64)) as usize;
            match inner.read(&mut buf[..want]) {
                Ok(0) => return Err(PackError::Truncated),
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    remaining -= n as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(PackError::Io(e.to_string())),
            }
        }

        inner
            .seek(SeekFrom::Start(self.bytes_written))
            .map_err(|e| PackError::Io(e.to_string()))?;
        let checksum = hasher.finalize().as_bytes().to_vec();
        inner
            .write_all(&checksum)
            .map_err(|e| PackError::Io(e.to_string()))?;
        inner.flush().map_err(|e| PackError::Io(e.to_string()))?;
        let bytes_written = self
            .bytes_written
            .checked_add(checksum.len() as u64)
            .ok_or(PackError::OffsetOverflow)?;
        Ok(StreamedPack {
            writer: inner,
            entries: self.entries,
            checksum,
            bytes_written,
        })
    }
}

/// A delta (gitformat-pack instruction stream) turning `base` into
/// `target`, or `None` when it would not be smaller than `max_size`.
pub fn create_delta(base: &[u8], target: &[u8], max_size: usize) -> Option<Vec<u8>> {
    delta::create(base, target, max_size)
}

/// Encode an idx in version 1 (fanout, then `offset(4) + name` records).
pub fn encode_idx_v1(index: &PackIndex) -> Result<Vec<u8>, PackError> {
    let mut buf = Vec::new();
    for count in index.fanout {
        buf.extend_from_slice(&count.to_be_bytes());
    }
    for e in &index.entries {
        let off = u32::try_from(e.offset).map_err(|_| PackError::OffsetOverflow)?;
        buf.extend_from_slice(&off.to_be_bytes());
        buf.extend_from_slice(e.oid.as_bytes());
    }
    buf.extend_from_slice(&index.pack_checksum);
    checksum::append_checksum(&mut buf, index.format);
    Ok(buf)
}

fn hash_id(format: ObjectFormat) -> u32 {
    match format {
        ObjectFormat::Sha1 => 1,
        ObjectFormat::Sha256 => 2,
    }
}

/// The `.rev` reverse index: idx positions in pack-offset order.
pub fn encode_rev(index: &PackIndex) -> Vec<u8> {
    let mut order: Vec<u32> = (0..index.entries.len() as u32).collect();
    order.sort_by_key(|i| index.entries[*i as usize].offset);
    let mut buf = Vec::new();
    buf.extend_from_slice(b"RIDX");
    buf.extend_from_slice(&1u32.to_be_bytes());
    buf.extend_from_slice(&hash_id(index.format).to_be_bytes());
    for i in order {
        buf.extend_from_slice(&i.to_be_bytes());
    }
    buf.extend_from_slice(&index.pack_checksum);
    checksum::append_checksum(&mut buf, index.format);
    buf
}

/// The `.mtimes` file of a cruft pack: one mtime per idx position.
pub fn encode_mtimes(index: &PackIndex, mtimes: &HashMap<Oid, u32>) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"MTME");
    buf.extend_from_slice(&1u32.to_be_bytes());
    buf.extend_from_slice(&hash_id(index.format).to_be_bytes());
    for e in &index.entries {
        buf.extend_from_slice(&mtimes.get(&e.oid).copied().unwrap_or(0).to_be_bytes());
    }
    buf.extend_from_slice(&index.pack_checksum);
    checksum::append_checksum(&mut buf, index.format);
    buf
}

/// Trailer checksum of `body` in `format` (for files such as bitmaps).
pub fn trailer(body: &mut Vec<u8>, format: ObjectFormat) {
    checksum::append_checksum(body, format);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::DecodedPack;
    use arks_object::RawObject;
    use arks_oid::OidKind;
    use std::io::Cursor;

    fn make_obj(kind: ObjectKind, payload: &[u8], format: ObjectFormat) -> (Oid, RawObject) {
        let obj = RawObject::new(kind, payload.to_vec());
        let oid = obj.oid(format).unwrap();
        (oid, obj)
    }

    #[test]
    fn streaming_matches_pack_writer_byte_for_byte_sha1_and_sha256() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let base_payload: Vec<u8> = (0..4096u32).map(|i| ((i * 7 + 3) % 251) as u8).collect();
            let mut target_ofs = base_payload.clone();
            target_ofs[512] ^= 0xaa;
            target_ofs.extend_from_slice(b"-ofs-suffix");
            let mut target_ref = base_payload.clone();
            target_ref[1024] ^= 0x55;
            target_ref.extend_from_slice(b"-ref-suffix");

            let (base_oid, base_obj) = make_obj(ObjectKind::Blob, &base_payload, format);
            let (ofs_oid, ofs_obj) = make_obj(ObjectKind::Blob, &target_ofs, format);
            let (ref_oid, ref_obj) = make_obj(ObjectKind::Blob, &target_ref, format);
            let (tree_oid, tree_obj) = make_obj(ObjectKind::Tree, b"tree-payload", format);
            let (commit_oid, commit_obj) = make_obj(ObjectKind::Commit, b"commit-payload", format);
            let (tag_oid, tag_obj) = make_obj(ObjectKind::Tag, b"tag-payload", format);

            let ofs_delta = create_delta(&base_payload, &target_ofs, usize::MAX).unwrap();
            let ref_delta = create_delta(&base_payload, &target_ref, usize::MAX).unwrap();

            let mut pre_comp = PackCompressor::new(Some(1));
            let pre_tag = pre_comp.compress(&tag_obj.payload).unwrap();

            let mut pw = PackWriter::new(format, 6, Some(1));
            pw.add_full(commit_oid, ObjectKind::Commit, &commit_obj.payload)
                .unwrap();
            pw.add_full(tree_oid, ObjectKind::Tree, &tree_obj.payload)
                .unwrap();
            pw.add_full(base_oid, ObjectKind::Blob, &base_obj.payload)
                .unwrap();
            pw.add_ofs_delta(ofs_oid, &base_oid, &ofs_delta).unwrap();
            pw.add_ref_delta(ref_oid, &base_oid, &ref_delta).unwrap();
            pw.add_full_precompressed(
                tag_oid,
                ObjectKind::Tag,
                tag_obj.payload.len() as u64,
                &pre_tag,
            )
            .unwrap();
            let written = pw.finish();

            let mut sw = StreamingPackWriter::new(Vec::new(), format, 6, Some(1)).unwrap();
            assert_eq!(sw.bytes_written(), HEADER_LEN as u64);
            assert_eq!(sw.entry_count(), 0);
            let commit_off = sw
                .add_full(commit_oid, ObjectKind::Commit, &commit_obj.payload)
                .unwrap();
            assert_eq!(commit_off, HEADER_LEN as u64);
            assert_eq!(sw.offset_of(&commit_oid), Some(commit_off));
            sw.add_full(tree_oid, ObjectKind::Tree, &tree_obj.payload)
                .unwrap();
            let base_off = sw
                .add_full(base_oid, ObjectKind::Blob, &base_obj.payload)
                .unwrap();
            sw.add_ofs_delta(ofs_oid, base_off, &ofs_delta).unwrap();
            sw.add_ref_delta(ref_oid, base_oid, &ref_delta).unwrap();
            sw.add_full_precompressed(tag_oid, ObjectKind::Tag, tag_obj.payload.len(), &pre_tag)
                .unwrap();
            assert_eq!(sw.entry_count(), 6);
            let streamed = sw.finish().unwrap();

            assert_eq!(streamed.writer, written.pack);
            assert_eq!(streamed.entries, written.entries);
            assert_eq!(streamed.checksum, written.checksum);
            assert_eq!(streamed.bytes_written, written.pack.len() as u64);

            let decoded = DecodedPack::decode(&streamed.writer, format).unwrap();
            assert_eq!(decoded.objects.len(), 6);
            assert_eq!(decoded.find(&base_oid).unwrap().object, base_obj);
            assert_eq!(decoded.find(&ofs_oid).unwrap().object, ofs_obj);
            assert_eq!(decoded.find(&ref_oid).unwrap().object, ref_obj);
            assert_eq!(decoded.find(&tag_oid).unwrap().object, tag_obj);
        }
    }

    #[test]
    fn streaming_finish_patching_count_matches_pack_writer_across_chunks() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            // Exceed 64 KiB so the streaming re-hash reads multiple chunks.
            let mut large = Vec::with_capacity(96 * 1024);
            let mut state: u32 = 0x9e37_79b9;
            for _ in 0..(96 * 1024) {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                large.push((state >> 24) as u8);
            }
            let mut large2 = large.clone();
            large2[1234] ^= 0xff;
            let delta = create_delta(&large, &large2, usize::MAX).unwrap();

            let (oid1, _) = make_obj(ObjectKind::Blob, &large, format);
            let (oid2, _) = make_obj(ObjectKind::Blob, &large2, format);
            let (oid3, _) = make_obj(ObjectKind::Blob, b"third-small", format);

            let mut pre = PackCompressor::new(Some(1));
            let delta_z = pre.compress(&delta).unwrap();
            let third_z = pre.compress(b"third-small").unwrap();

            let mut pw = PackWriter::new(format, 0, Some(1));
            pw.add_full(oid1, ObjectKind::Blob, &large).unwrap();
            pw.add_ofs_delta_precompressed(oid2, &oid1, delta.len() as u64, &delta_z)
                .unwrap();
            pw.add_ref_delta_precompressed(oid3, &oid1, delta.len() as u64, &delta_z)
                .unwrap();
            pw.add_full_precompressed(
                oid3,
                ObjectKind::Blob,
                b"third-small".len() as u64,
                &third_z,
            )
            .unwrap();
            let written = pw.finish();

            // Declared count = 0 (placeholder), actual = 4 -> triggers seek + patch + 64 KiB re-hash.
            let mut sw =
                StreamingPackWriter::new(Cursor::new(Vec::new()), format, 0, Some(1)).unwrap();
            let off1 = sw.add_full(oid1, ObjectKind::Blob, &large).unwrap();
            sw.add_ofs_delta_precompressed(oid2, off1, delta.len(), &delta_z)
                .unwrap();
            sw.add_ref_delta_precompressed(oid3, oid1, delta.len(), &delta_z)
                .unwrap();
            sw.add_full_precompressed(oid3, ObjectKind::Blob, b"third-small".len(), &third_z)
                .unwrap();
            let streamed = sw.finish_patching_count().unwrap();

            assert_eq!(streamed.writer.into_inner(), written.pack);
            assert_eq!(streamed.entries, written.entries);
            assert_eq!(streamed.checksum, written.checksum);
            assert_eq!(streamed.bytes_written, written.pack.len() as u64);

            // Matching count delegates directly without re-hashing.
            let mut exact =
                StreamingPackWriter::new(Cursor::new(Vec::new()), format, 1, Some(1)).unwrap();
            exact.add_full(oid1, ObjectKind::Blob, &large).unwrap();
            let exact_out = exact.finish_patching_count().unwrap();
            let decoded = DecodedPack::decode(exact_out.writer.get_ref(), format).unwrap();
            assert_eq!(decoded.objects.len(), 1);
            assert_eq!(decoded.objects[0].oid, oid1);
        }
    }

    #[test]
    fn streaming_count_mismatch_and_invalid_inputs_fail_closed() {
        let (oid1, _) = make_obj(ObjectKind::Blob, b"alpha", ObjectFormat::Sha1);
        let (oid2, _) = make_obj(ObjectKind::Blob, b"beta", ObjectFormat::Sha1);

        // Fewer entries than declared.
        let mut sw = StreamingPackWriter::new(Vec::new(), ObjectFormat::Sha1, 2, Some(1)).unwrap();
        sw.add_full(oid1, ObjectKind::Blob, b"alpha").unwrap();
        let err = sw.finish().err().unwrap();
        assert_eq!(
            err,
            PackError::CountMismatch {
                declared: 2,
                actual: 1
            }
        );

        // More entries than declared.
        let mut sw = StreamingPackWriter::new(Vec::new(), ObjectFormat::Sha1, 1, Some(1)).unwrap();
        sw.add_full(oid1, ObjectKind::Blob, b"alpha").unwrap();
        sw.add_full(oid2, ObjectKind::Blob, b"beta").unwrap();
        let err = sw.finish().err().unwrap();
        assert_eq!(
            err,
            PackError::CountMismatch {
                declared: 1,
                actual: 2
            }
        );

        // Invalid ofs-delta base offset and wrong OID width for ref-delta.
        let mut sw = StreamingPackWriter::new(Vec::new(), ObjectFormat::Sha1, 1, Some(1)).unwrap();
        assert_eq!(
            sw.add_ofs_delta(oid1, 0, b"x"),
            Err(PackError::BadOfsOffset)
        );
        assert_eq!(
            sw.add_ofs_delta(oid1, sw.bytes_written(), b"x"),
            Err(PackError::BadOfsOffset)
        );
        let sha256_oid = Oid::from_bytes(OidKind::Sha256, &[0x11; 32]).unwrap();
        assert_eq!(
            sw.add_ref_delta(oid1, sha256_oid, b"x"),
            Err(PackError::OidWidth)
        );

        // Empty pack matches PackWriter byte-for-byte.
        let empty_pw = PackWriter::new(ObjectFormat::Sha1, 0, None).finish();
        let empty_sw = StreamingPackWriter::new(Vec::new(), ObjectFormat::Sha1, 0, None)
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(empty_sw.writer, empty_pw.pack);
        assert_eq!(empty_sw.checksum, empty_pw.checksum);
        assert_eq!(empty_sw.bytes_written, empty_pw.pack.len() as u64);
    }
}
