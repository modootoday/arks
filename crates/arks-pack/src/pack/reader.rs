//! Random-access packfile v2 reader backed by `.idx` v2 + positional `pread` I/O.
//!
//! Primary: <https://git-scm.com/docs/gitformat-pack>
//!
//! Resolves individual objects (including `OBJ_OFS_DELTA` and `OBJ_REF_DELTA`
//! chains) on demand without inflating unrelated objects in the packfile.
//! Uses `FileExt::read_at` on Unix (lock-free `pread64`) and a `Mutex<File>`
//! fallback on non-Unix platforms so the crate retains `#![forbid(unsafe_code)]`.

use super::entry::{
    OBJ_OFS_DELTA, OBJ_REF_DELTA, kind_of_type, read_ofs_offset, read_type_and_size, validate_type,
};
use super::header::{self, HEADER_LEN};
use crate::checksum;
use crate::delta::apply_delta;
use crate::error::PackError;
use crate::idx::PackIndexView;
use arks_hash::ObjectFormat;
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use flate2::{Decompress, FlushDecompress, Status};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// Initial positional read size for huge (>64 MiB) streaming pack reads.
const INITIAL_READ_BUF: usize = 2 * 1024;
/// Streaming read chunk size when an entry exceeds [`INITIAL_READ_BUF`].
const STREAM_CHUNK: usize = 64 * 1024;
/// Demand-paged chunk size (64 KiB) for safe-Rust windowing (`mmap` analog).
const CHUNK_SHIFT: usize = 16;
const CHUNK_SIZE: usize = 1 << CHUNK_SHIFT;
/// Packs up to 64 MiB use 64 KiB demand-paged `OnceLock` chunks; larger packs
/// stream positionally to keep memory bounded.
const CHUNKED_PACK_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum number of resolved objects kept in the per-pack base/metadata cache.
const MAX_CACHE_ENTRIES: usize = 4096;
/// Maximum payload size (bytes) eligible for the hot base/tree cache.
const MAX_CACHED_PAYLOAD_BYTES: usize = 256 * 1024;
/// Guard against corrupted cyclic delta chains.
const MAX_DELTA_DEPTH: usize = 512;

thread_local! {
    /// Reusable zlib-rs inflate state (~38 KiB) so deep commit/tree walks do not
    /// allocate and zero a fresh decoder per object.
    static PACK_INFLATE: RefCell<Decompress> = RefCell::new(Decompress::new(true));
    /// Reusable scratch buffer for zero-allocation `visit_at_offset` scans.
    static PACK_SCRATCH: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(8192));
    /// Reusable scratch buffer for depth-1 cached-base `OBJ_OFS_DELTA` inflates.
    static PACK_DELTA_SCRATCH: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(4096));
}

/// Random-access reader for one `.pack` + `.idx` pair.
#[derive(Debug)]
pub struct PackReader {
    index: PackIndexView,
    format: ObjectFormat,
    body_limit: u64,
    #[cfg(unix)]
    file: File,
    #[cfg(not(unix))]
    file: std::sync::Mutex<File>,
    /// Demand-paged 64 KiB pack chunks (`body_limit <= 64 MiB`). Chunk 0 is
    /// populated during [`Self::open`] alongside pack header validation so
    /// commit-region walks (`log`, `show`, `rev-list`) pay zero extra syscalls.
    chunks: Vec<OnceLock<Vec<u8>>>,
    /// Lock-free fast guard: false until at least one object is stored in `cache`.
    has_cache: AtomicBool,
    /// Bounded cache of resolved objects keyed by pack byte offset (delta bases
    /// and trees) so deep walks and delta chains avoid repeated inflates.
    cache: RwLock<HashMap<u64, Arc<RawObject>>>,
}

impl PackReader {
    /// Open a `.pack` + `.idx` pair for random-access reads.
    ///
    /// Tries `format` first, validating `.idx` v2 bounds and the 12-byte `.pack` header.
    pub fn open(
        pack_path: &Path,
        idx_path: &Path,
        format: ObjectFormat,
    ) -> Result<Self, PackError> {
        let idx_bytes = fs::read(idx_path).map_err(|e| PackError::Io(e.to_string()))?;
        let index = PackIndexView::from_bytes(idx_bytes, format)?;
        let file = File::open(pack_path).map_err(|e| PackError::Io(e.to_string()))?;
        let file_len = file
            .metadata()
            .map_err(|e| PackError::Io(e.to_string()))?
            .len();
        let hash_len = format.digest_len() as u64;
        if file_len < HEADER_LEN as u64 + hash_len {
            return Err(PackError::Truncated);
        }
        let body_limit = file_len - hash_len;

        let chunks = if body_limit <= CHUNKED_PACK_MAX_BYTES {
            let first_len = (body_limit as usize).min(CHUNK_SIZE);
            let mut chunk0 = vec![0u8; first_len];
            read_exact_at_file(&file, 0, &mut chunk0)?;
            let (_version, _count) = header::parse_header(&chunk0[..HEADER_LEN])?;
            let n_chunks = (body_limit as usize).div_ceil(CHUNK_SIZE);
            let mut chunks = Vec::with_capacity(n_chunks);
            let slot0 = OnceLock::new();
            let _ = slot0.set(chunk0);
            chunks.push(slot0);
            chunks.resize_with(n_chunks, OnceLock::new);
            chunks
        } else {
            let mut hdr = [0u8; HEADER_LEN];
            read_exact_at_file(&file, 0, &mut hdr)?;
            let (_version, _count) = header::parse_header(&hdr)?;
            Vec::new()
        };

        Ok(Self {
            index,
            format,
            body_limit,
            #[cfg(unix)]
            file,
            #[cfg(not(unix))]
            file: std::sync::Mutex::new(file),
            chunks,
            has_cache: AtomicBool::new(false),
            cache: RwLock::new(HashMap::new()),
        })
    }

    pub fn index(&self) -> &PackIndexView {
        &self.index
    }

    pub fn format(&self) -> ObjectFormat {
        self.format
    }

    #[inline]
    fn get_chunk(&self, idx: usize) -> Result<&[u8], PackError> {
        let slot = self.chunks.get(idx).ok_or(PackError::Truncated)?;
        if let Some(buf) = slot.get() {
            return Ok(buf.as_slice());
        }
        let off = (idx as u64) << CHUNK_SHIFT;
        if off >= self.body_limit {
            return Err(PackError::Truncated);
        }
        let len = ((self.body_limit - off) as usize).min(CHUNK_SIZE);
        let mut buf = vec![0u8; len];
        let got = self.read_some_at(off, &mut buf)?;
        if got != len {
            return Err(PackError::Truncated);
        }
        let _ = slot.set(buf);
        Ok(slot.get().expect("chunk just set").as_slice())
    }

    /// Read up to `out.len()` bytes starting at `offset` across chunk boundaries.
    fn copy_header_window(&self, offset: u64, out: &mut [u8; 64]) -> Result<usize, PackError> {
        let avail = (self.body_limit.saturating_sub(offset) as usize).min(out.len());
        if avail == 0 {
            return Ok(0);
        }
        let mut copied = 0usize;
        let mut c_idx = (offset >> CHUNK_SHIFT) as usize;
        let mut l = (offset as usize) & (CHUNK_SIZE - 1);
        while copied < avail {
            let chunk = self.get_chunk(c_idx)?;
            let take = (chunk.len() - l).min(avail - copied);
            out[copied..copied + take].copy_from_slice(&chunk[l..l + take]);
            copied += take;
            c_idx += 1;
            l = 0;
        }
        Ok(copied)
    }

    /// Look up `oid` in this pack's `.idx` and decode only that object (plus its
    /// delta chain, if any). Returns `Ok(None)` when `oid` is not in this pack.
    pub fn read_object(
        &self,
        oid: &Oid,
        resolve_ref: &dyn Fn(&Oid) -> Option<Arc<RawObject>>,
    ) -> Result<Option<Arc<RawObject>>, PackError> {
        let Some(offset) = self.index.find_offset(oid) else {
            return Ok(None);
        };
        self.read_at_offset(offset, resolve_ref).map(Some)
    }

    /// Visit the decoded `(kind, payload)` at `offset` without allocating a
    /// `Vec<u8>` or `Arc<RawObject>` when the entry is an undeltified base object
    /// (the common case for commits in `log`, `rev-list`, `show`, `blame`).
    pub fn visit_at_offset<R>(
        &self,
        offset: u64,
        resolve_ref: &dyn Fn(&Oid) -> Option<Arc<RawObject>>,
        f: impl FnOnce(ObjectKind, &[u8]) -> R,
    ) -> Result<R, PackError> {
        if let Some(hit) = self.cache_get(offset) {
            return Ok(f(hit.kind, &hit.payload));
        }
        if !self.chunks.is_empty() && offset >= HEADER_LEN as u64 && offset < self.body_limit {
            let c_idx = (offset >> CHUNK_SHIFT) as usize;
            let l = (offset as usize) & (CHUNK_SIZE - 1);
            let chunk = self.get_chunk(c_idx)?;
            let mut hdr_buf = [0u8; 64];
            let slice: &[u8] = if chunk.len() - l >= 16 {
                &chunk[l..]
            } else {
                let n = self.copy_header_window(offset, &mut hdr_buf)?;
                &hdr_buf[..n]
            };
            let (type_id, declared, hdr_len) = read_type_and_size(slice)?;
            validate_type(type_id)?;
            if type_id != OBJ_OFS_DELTA && type_id != OBJ_REF_DELTA {
                let kind = kind_of_type(type_id)?;
                let data_off = offset + hdr_len as u64;
                return PACK_SCRATCH.with(|cell| {
                    if let Ok(mut scratch) = cell.try_borrow_mut() {
                        self.inflate_from_chunks_into(data_off, declared, &mut scratch)?;
                        Ok(f(kind, &scratch))
                    } else {
                        let mut local = Vec::new();
                        self.inflate_from_chunks_into(data_off, declared, &mut local)?;
                        Ok(f(kind, &local))
                    }
                });
            }
        }
        let obj = self.read_at_offset(offset, resolve_ref)?;
        Ok(f(obj.kind, &obj.payload))
    }

    /// Decode the pack entry starting at `offset` (resolving delta chains iteratively).
    pub fn read_at_offset(
        &self,
        offset: u64,
        resolve_ref: &dyn Fn(&Oid) -> Option<Arc<RawObject>>,
    ) -> Result<Arc<RawObject>, PackError> {
        if let Some(hit) = self.cache_get(offset) {
            return Ok(hit);
        }

        if !self.chunks.is_empty() {
            return self.read_at_offset_chunked(offset, resolve_ref);
        }

        let mut chain: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut cur_off = offset;
        let base_obj: Arc<RawObject> = loop {
            if chain.len() > MAX_DELTA_DEPTH {
                return Err(PackError::BadDelta("delta depth limit exceeded"));
            }
            if let Some(hit) = self.cache_get(cur_off) {
                break hit;
            }
            if cur_off < HEADER_LEN as u64 || cur_off >= self.body_limit {
                return Err(PackError::Truncated);
            }

            let avail = (self.body_limit - cur_off) as usize;
            let first_len = avail.min(INITIAL_READ_BUF);
            let mut buf = [0u8; INITIAL_READ_BUF];
            let n_read = self.read_some_at(cur_off, &mut buf[..first_len])?;
            if n_read == 0 {
                return Err(PackError::Truncated);
            }
            let slice = &buf[..n_read];
            let (type_id, declared, hdr_len) = read_type_and_size(slice)?;
            validate_type(type_id)?;

            if type_id == OBJ_OFS_DELTA {
                if hdr_len >= n_read {
                    return Err(PackError::Truncated);
                }
                let (rel, ofs_len) = read_ofs_offset(&slice[hdr_len..])?;
                if rel == 0 || rel > cur_off {
                    return Err(PackError::BadOfsOffset);
                }
                let data_off = cur_off + (hdr_len + ofs_len) as u64;
                let initial = &slice[(hdr_len + ofs_len)..];
                let delta = self.inflate_entry(data_off, initial, declared)?;
                chain.push((cur_off, delta));
                cur_off -= rel;
                continue;
            }

            if type_id == OBJ_REF_DELTA {
                let hash_len = self.format.digest_len();
                let oid_end = hdr_len.checked_add(hash_len).ok_or(PackError::Truncated)?;
                if oid_end > n_read {
                    return Err(PackError::Truncated);
                }
                let base_oid =
                    Oid::from_bytes(checksum::oid_kind(self.format), &slice[hdr_len..oid_end])?;
                let data_off = cur_off + oid_end as u64;
                let initial = &slice[oid_end..];
                let delta = self.inflate_entry(data_off, initial, declared)?;
                chain.push((cur_off, delta));
                if let Some(base_off) = self.index.find_offset(&base_oid) {
                    cur_off = base_off;
                    continue;
                }
                if let Some(ext_base) = resolve_ref(&base_oid) {
                    break ext_base;
                }
                return Err(PackError::DeltaBaseMissing);
            }

            let kind = kind_of_type(type_id)?;
            let data_off = cur_off + hdr_len as u64;
            let initial = &slice[hdr_len..];
            let payload = self.inflate_entry(data_off, initial, declared)?;
            let obj = Arc::new(RawObject::new(kind, payload));
            // Cache delta bases and trees; skip standalone commits to avoid write-lock
            // churn during linear history walks where each commit is visited once.
            if !chain.is_empty() || kind == ObjectKind::Tree {
                self.cache_put(cur_off, Arc::clone(&obj));
            }
            break obj;
        };

        self.apply_delta_chain(base_obj, chain)
    }

    fn read_at_offset_chunked(
        &self,
        offset: u64,
        resolve_ref: &dyn Fn(&Oid) -> Option<Arc<RawObject>>,
    ) -> Result<Arc<RawObject>, PackError> {
        let mut chain: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut cur_off = offset;
        let mut pending_base_cache: Option<(u64, Arc<RawObject>)> = None;
        let base_obj: Arc<RawObject> = loop {
            if chain.len() > MAX_DELTA_DEPTH {
                return Err(PackError::BadDelta("delta depth limit exceeded"));
            }
            if let Some(hit) = self.cache_get(cur_off) {
                break hit;
            }
            if cur_off < HEADER_LEN as u64 || cur_off >= self.body_limit {
                return Err(PackError::Truncated);
            }
            let c_idx = (cur_off >> CHUNK_SHIFT) as usize;
            let l = (cur_off as usize) & (CHUNK_SIZE - 1);
            let chunk = self.get_chunk(c_idx)?;
            let mut hdr_buf = [0u8; 64];
            let slice: &[u8] = if chunk.len() - l >= 64 {
                &chunk[l..]
            } else {
                let n = self.copy_header_window(cur_off, &mut hdr_buf)?;
                &hdr_buf[..n]
            };
            let (type_id, declared, hdr_len) = read_type_and_size(slice)?;
            validate_type(type_id)?;

            if type_id == OBJ_OFS_DELTA {
                if hdr_len >= slice.len() {
                    return Err(PackError::Truncated);
                }
                let (rel, ofs_len) = read_ofs_offset(&slice[hdr_len..])?;
                if rel == 0 || rel > cur_off {
                    return Err(PackError::BadOfsOffset);
                }
                let data_off = cur_off + (hdr_len + ofs_len) as u64;
                if chain.is_empty() {
                    let base_off = cur_off - rel;
                    if let Some(base_hit) = self.cache_get(base_off) {
                        let payload = PACK_DELTA_SCRATCH.with(|cell| {
                            if let Ok(mut scratch) = cell.try_borrow_mut() {
                                let res = self
                                    .inflate_from_chunks_into(data_off, declared, &mut scratch)
                                    .and_then(|()| apply_delta(&base_hit.payload, &scratch));
                                if scratch.capacity() > MAX_CACHED_PAYLOAD_BYTES {
                                    *scratch = Vec::new();
                                }
                                res
                            } else {
                                let mut local = Vec::new();
                                self.inflate_from_chunks_into(data_off, declared, &mut local)?;
                                apply_delta(&base_hit.payload, &local)
                            }
                        })?;
                        let resolved = Arc::new(RawObject::new(base_hit.kind, payload));
                        if resolved.kind == ObjectKind::Tree {
                            self.cache_put(cur_off, Arc::clone(&resolved));
                        }
                        return Ok(resolved);
                    }
                }
                let mut delta = Vec::new();
                self.inflate_from_chunks_into(data_off, declared, &mut delta)?;
                chain.push((cur_off, delta));
                cur_off -= rel;
                continue;
            }

            if type_id == OBJ_REF_DELTA {
                let hash_len = self.format.digest_len();
                let oid_end = hdr_len.checked_add(hash_len).ok_or(PackError::Truncated)?;
                if oid_end > slice.len() {
                    return Err(PackError::Truncated);
                }
                let base_oid =
                    Oid::from_bytes(checksum::oid_kind(self.format), &slice[hdr_len..oid_end])?;
                let data_off = cur_off + oid_end as u64;
                let mut delta = Vec::new();
                self.inflate_from_chunks_into(data_off, declared, &mut delta)?;
                chain.push((cur_off, delta));
                if let Some(base_off) = self.index.find_offset(&base_oid) {
                    cur_off = base_off;
                    continue;
                }
                if let Some(ext_base) = resolve_ref(&base_oid) {
                    break ext_base;
                }
                return Err(PackError::DeltaBaseMissing);
            }

            let kind = kind_of_type(type_id)?;
            let data_off = cur_off + hdr_len as u64;
            let mut payload = Vec::new();
            self.inflate_from_chunks_into(data_off, declared, &mut payload)?;
            let obj = Arc::new(RawObject::new(kind, payload));
            if !chain.is_empty() || kind == ObjectKind::Tree {
                pending_base_cache = Some((cur_off, Arc::clone(&obj)));
            }
            break obj;
        };

        if chain.is_empty() {
            if let Some((off, obj)) = pending_base_cache {
                self.cache_put(off, obj);
            }
            return Ok(base_obj);
        }
        self.apply_delta_chain_with_base(base_obj, chain, pending_base_cache)
    }

    fn apply_delta_chain(
        &self,
        base_obj: Arc<RawObject>,
        chain: Vec<(u64, Vec<u8>)>,
    ) -> Result<Arc<RawObject>, PackError> {
        self.apply_delta_chain_with_base(base_obj, chain, None)
    }

    fn apply_delta_chain_with_base(
        &self,
        base_obj: Arc<RawObject>,
        mut chain: Vec<(u64, Vec<u8>)>,
        pending_base_cache: Option<(u64, Arc<RawObject>)>,
    ) -> Result<Arc<RawObject>, PackError> {
        let mut resolved = base_obj;
        let mut to_cache: Vec<(u64, Arc<RawObject>)> = Vec::new();
        if let Some(entry) = pending_base_cache {
            to_cache.push(entry);
        }
        while let Some((entry_off, delta)) = chain.pop() {
            let payload = apply_delta(&resolved.payload, &delta)?;
            resolved = Arc::new(RawObject::new(resolved.kind, payload));
            // Cache intermediate delta bases and trees.
            if !chain.is_empty() || resolved.kind == ObjectKind::Tree {
                to_cache.push((entry_off, Arc::clone(&resolved)));
            }
        }
        if !to_cache.is_empty() {
            self.cache_put_batch(&to_cache);
        }
        Ok(resolved)
    }

    fn inflate_from_chunks_into(
        &self,
        data_off: u64,
        declared: u64,
        out: &mut Vec<u8>,
    ) -> Result<(), PackError> {
        let expected = usize::try_from(declared).map_err(|_| PackError::SizeOverflow)?;
        out.clear();
        // Reserve `expected + 1` so zlib-rs finishes reading the 4-byte Adler32
        // trailer and returns `Status::StreamEnd` in a single call with zero realloc.
        out.reserve(expected.saturating_add(1));
        PACK_INFLATE.with(|cell| {
            let mut dec = cell.borrow_mut();
            dec.reset(true);
            let mut c_idx = (data_off >> CHUNK_SHIFT) as usize;
            let mut pos = (data_off as usize) & (CHUNK_SIZE - 1);
            loop {
                let slice = self.get_chunk(c_idx)?;
                if pos >= slice.len() {
                    c_idx += 1;
                    pos = 0;
                    continue;
                }
                let in_before = dec.total_in();
                let out_before = dec.total_out();
                if out.len() == out.capacity() {
                    if out.len() > expected {
                        return Err(PackError::SizeMismatch {
                            declared,
                            actual: out.len(),
                        });
                    }
                    out.reserve((expected + 1).saturating_sub(out.len()).max(64));
                }
                let status = dec
                    .decompress_vec(&slice[pos..], out, FlushDecompress::None)
                    .map_err(|e| PackError::Zlib(e.to_string()))?;
                let consumed = (dec.total_in() - in_before) as usize;
                let produced = (dec.total_out() - out_before) as usize;
                pos += consumed;
                if out.len() > expected {
                    return Err(PackError::SizeMismatch {
                        declared,
                        actual: out.len(),
                    });
                }
                match status {
                    Status::StreamEnd => {
                        if out.len() != expected {
                            return Err(PackError::SizeMismatch {
                                declared,
                                actual: out.len(),
                            });
                        }
                        return Ok(());
                    }
                    Status::Ok => {
                        if pos >= slice.len() {
                            c_idx += 1;
                            pos = 0;
                        } else if consumed == 0 && produced == 0 {
                            return Err(PackError::Zlib("truncated or stalled zlib stream".into()));
                        }
                    }
                    Status::BufError => {
                        if out.len() == out.capacity() {
                            out.reserve(64);
                        } else if pos >= slice.len() {
                            c_idx += 1;
                            pos = 0;
                        } else if consumed == 0 && produced == 0 {
                            return Err(PackError::Zlib("truncated zlib stream".into()));
                        }
                    }
                }
            }
        })
    }

    fn inflate_entry(
        &self,
        data_off: u64,
        initial: &[u8],
        declared: u64,
    ) -> Result<Vec<u8>, PackError> {
        let expected = usize::try_from(declared).map_err(|_| PackError::SizeOverflow)?;
        PACK_INFLATE.with(|cell| {
            let mut dec = cell.borrow_mut();
            dec.reset(true);
            let mut out = Vec::with_capacity(expected.saturating_add(1));
            let mut file_pos = data_off + initial.len() as u64;
            let mut chunk_buf: Vec<u8> = Vec::new();
            let mut cur_slice: &[u8] = initial;
            let mut cur_pos: usize = 0;

            loop {
                if cur_pos >= cur_slice.len() {
                    if file_pos >= self.body_limit {
                        return Err(PackError::Zlib("truncated zlib stream".into()));
                    }
                    let rem = (self.body_limit - file_pos) as usize;
                    let want = rem.min(STREAM_CHUNK);
                    chunk_buf.resize(want, 0);
                    let got = self.read_some_at(file_pos, &mut chunk_buf)?;
                    if got == 0 {
                        return Err(PackError::Zlib("truncated zlib stream".into()));
                    }
                    chunk_buf.truncate(got);
                    file_pos += got as u64;
                    cur_slice = &chunk_buf;
                    cur_pos = 0;
                }

                let in_before = dec.total_in();
                let out_before = dec.total_out();
                if out.len() == out.capacity() {
                    if out.len() > expected {
                        return Err(PackError::SizeMismatch {
                            declared,
                            actual: out.len(),
                        });
                    }
                    out.reserve((expected + 1).saturating_sub(out.len()).max(64));
                }
                let status = dec
                    .decompress_vec(&cur_slice[cur_pos..], &mut out, FlushDecompress::None)
                    .map_err(|e| PackError::Zlib(e.to_string()))?;
                let consumed = (dec.total_in() - in_before) as usize;
                let produced = (dec.total_out() - out_before) as usize;
                cur_pos += consumed;

                if out.len() > expected {
                    return Err(PackError::SizeMismatch {
                        declared,
                        actual: out.len(),
                    });
                }
                match status {
                    Status::StreamEnd => {
                        if out.len() != expected {
                            return Err(PackError::SizeMismatch {
                                declared,
                                actual: out.len(),
                            });
                        }
                        return Ok(out);
                    }
                    Status::Ok => {
                        if consumed == 0 && produced == 0 && cur_pos < cur_slice.len() {
                            return Err(PackError::Zlib("stalled zlib inflate".into()));
                        }
                    }
                    Status::BufError => {
                        if out.len() == out.capacity() {
                            out.reserve(64);
                        } else if cur_pos < cur_slice.len() && consumed == 0 && produced == 0 {
                            return Err(PackError::Zlib("zlib buffer error".into()));
                        }
                    }
                }
            }
        })
    }

    #[inline]
    fn cache_get(&self, offset: u64) -> Option<Arc<RawObject>> {
        if !self.has_cache.load(Ordering::Acquire) {
            return None;
        }
        let g = self.cache.read().unwrap_or_else(|e| e.into_inner());
        g.get(&offset).map(Arc::clone)
    }

    fn cache_put(&self, offset: u64, obj: Arc<RawObject>) {
        if obj.payload.len() > MAX_CACHED_PAYLOAD_BYTES {
            return;
        }
        let mut g = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if g.len() >= MAX_CACHE_ENTRIES {
            g.clear();
        }
        g.insert(offset, obj);
        self.has_cache.store(true, Ordering::Release);
    }

    fn cache_put_batch(&self, entries: &[(u64, Arc<RawObject>)]) {
        let mut g = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if g.len() + entries.len() >= MAX_CACHE_ENTRIES {
            g.clear();
        }
        let mut inserted = false;
        for (off, obj) in entries {
            if obj.payload.len() <= MAX_CACHED_PAYLOAD_BYTES {
                g.insert(*off, Arc::clone(obj));
                inserted = true;
            }
        }
        if inserted {
            self.has_cache.store(true, Ordering::Release);
        }
    }

    fn read_some_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, PackError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let mut total = 0usize;
            while total < buf.len() {
                match self.file.read_at(&mut buf[total..], offset + total as u64) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(PackError::Io(e.to_string())),
                }
            }
            Ok(total)
        }
        #[cfg(not(unix))]
        {
            use std::io::{Read, Seek, SeekFrom};
            let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
            f.seek(SeekFrom::Start(offset))
                .map_err(|e| PackError::Io(e.to_string()))?;
            let mut total = 0usize;
            while total < buf.len() {
                match f.read(&mut buf[total..]) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(PackError::Io(e.to_string())),
                }
            }
            Ok(total)
        }
    }
}

fn read_exact_at_file(file: &File, offset: u64, buf: &mut [u8]) -> Result<(), PackError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)
            .map_err(|e| PackError::Io(e.to_string()))
    }
    #[cfg(not(unix))]
    {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = file.try_clone().map_err(|e| PackError::Io(e.to_string()))?;
        f.seek(SeekFrom::Start(offset))
            .map_err(|e| PackError::Io(e.to_string()))?;
        f.read_exact(buf).map_err(|e| PackError::Io(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idx::PackIndex;
    use crate::writer::{PackWriter, create_delta};

    fn make_obj(kind: ObjectKind, payload: &[u8]) -> (Oid, RawObject) {
        let obj = RawObject::new(kind, payload.to_vec());
        let oid = obj.oid(ObjectFormat::Sha1).unwrap();
        (oid, obj)
    }

    #[test]
    fn depth1_cached_base_ofs_delta_fast_path_and_reentrant_fallback() {
        let tree_base: Vec<u8> = (0..1024u32).map(|i| ((i * 11 + 5) % 251) as u8).collect();
        let mut tree_child1 = tree_base.clone();
        tree_child1[100] ^= 0xff;
        let mut tree_child2 = tree_base.clone();
        tree_child2[200] ^= 0xaa;

        let d1 = create_delta(&tree_base, &tree_child1, usize::MAX).unwrap();
        let d2 = create_delta(&tree_base, &tree_child2, usize::MAX).unwrap();
        // Craft an invalid delta (wrong base size) to verify error parity on fast path.
        let bad_delta = vec![0x01u8, 0x01, 0x01, b'x'];

        let (base_oid, base_obj) = make_obj(ObjectKind::Tree, &tree_base);
        let (c1_oid, c1_obj) = make_obj(ObjectKind::Tree, &tree_child1);
        let (c2_oid, c2_obj) = make_obj(ObjectKind::Tree, &tree_child2);
        let (bad_oid, _) = make_obj(ObjectKind::Tree, b"corrupt-placeholder");

        let mut pw = PackWriter::new(ObjectFormat::Sha1, 4, Some(1));
        pw.add_full(base_oid, ObjectKind::Tree, &tree_base).unwrap();
        pw.add_ofs_delta(c1_oid, &base_oid, &d1).unwrap();
        pw.add_ofs_delta(c2_oid, &base_oid, &d2).unwrap();
        pw.add_ofs_delta(bad_oid, &base_oid, &bad_delta).unwrap();
        let written = pw.finish();

        let idx_bytes =
            PackIndex::from_entries(ObjectFormat::Sha1, written.entries, written.checksum)
                .unwrap()
                .encode()
                .unwrap();

        let tmp = std::env::temp_dir().join(format!(
            "arks-reader-depth1-fastpath-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&tmp);
        let pack_path = tmp.join("fast.pack");
        let idx_path = tmp.join("fast.idx");
        fs::write(&pack_path, &written.pack).unwrap();
        fs::write(&idx_path, &idx_bytes).unwrap();

        let reader = PackReader::open(&pack_path, &idx_path, ObjectFormat::Sha1).unwrap();

        // Populate cache with the Tree base first.
        let got_base = reader.read_object(&base_oid, &|_| None).unwrap().unwrap();
        assert_eq!(*got_base, base_obj);
        let base_off = reader.index().find_offset(&base_oid).unwrap();
        assert!(reader.cache_get(base_off).is_some());

        // Depth-1 OFS_DELTA hits the PACK_DELTA_SCRATCH fast path and caches the resolved Tree.
        let got_c1 = reader.read_object(&c1_oid, &|_| None).unwrap().unwrap();
        assert_eq!(*got_c1, c1_obj);
        let c1_off = reader.index().find_offset(&c1_oid).unwrap();
        assert!(reader.cache_get(c1_off).is_some());

        // Hold a mutable borrow of PACK_DELTA_SCRATCH to exercise the re-entrant fallback safely.
        PACK_DELTA_SCRATCH.with(|cell| {
            let _held = cell.borrow_mut();
            let got_c2 = reader.read_object(&c2_oid, &|_| None).unwrap().unwrap();
            assert_eq!(*got_c2, c2_obj);
        });

        // Invalid delta on the depth-1 fast path returns identical BadDelta error.
        let err = reader.read_object(&bad_oid, &|_| None).unwrap_err();
        assert_eq!(err, PackError::BadDelta("base size mismatch"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
