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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// Initial positional read size for small queries and large (>16 MiB) streaming pack reads.
const INITIAL_READ_BUF: usize = 2 * 1024;
/// Streaming read chunk size when an entry exceeds [`INITIAL_READ_BUF`].
const STREAM_CHUNK: usize = 64 * 1024;
/// Packs up to this size are lazily promoted into memory after [`MEM_PROMOTE_READS`]
/// reads, avoiding full-pack copies on tiny queries (`log -n 1`, `show`) while giving
/// zero-syscall random access on deeper walks (`rev-list`, `log`, `blame`).
const IN_MEMORY_PACK_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Number of reads before promoting a small (`<= 16 MiB`) pack into memory.
const MEM_PROMOTE_READS: usize = 32;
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
    /// Read counter used to lazily promote small packs into memory on deep walks.
    reads: AtomicUsize,
    /// Lazy in-memory copy of the pack body when `body_limit <= IN_MEMORY_PACK_MAX_BYTES`.
    mem: OnceLock<Option<Vec<u8>>>,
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
        let mut hdr = [0u8; HEADER_LEN];
        read_exact_at_file(&file, 0, &mut hdr)?;
        let (_version, _count) = header::parse_header(&hdr)?;

        Ok(Self {
            index,
            format,
            body_limit: file_len - hash_len,
            #[cfg(unix)]
            file,
            #[cfg(not(unix))]
            file: std::sync::Mutex::new(file),
            reads: AtomicUsize::new(0),
            mem: OnceLock::new(),
            cache: RwLock::new(HashMap::new()),
        })
    }

    pub fn index(&self) -> &PackIndexView {
        &self.index
    }

    pub fn format(&self) -> ObjectFormat {
        self.format
    }

    fn mem_body(&self) -> Option<&[u8]> {
        if let Some(loaded) = self.mem.get() {
            return loaded.as_deref();
        }
        if self.body_limit > IN_MEMORY_PACK_MAX_BYTES {
            return None;
        }
        if self.reads.fetch_add(1, Ordering::Relaxed) + 1 < MEM_PROMOTE_READS {
            return None;
        }
        self.mem
            .get_or_init(|| {
                let len = usize::try_from(self.body_limit).ok()?;
                let mut buf = vec![0u8; len];
                let got = self.read_some_at(0, &mut buf).ok()?;
                if got != len {
                    return None;
                }
                Some(buf)
            })
            .as_deref()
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

    /// Decode the pack entry starting at `offset` (resolving delta chains iteratively).
    pub fn read_at_offset(
        &self,
        offset: u64,
        resolve_ref: &dyn Fn(&Oid) -> Option<Arc<RawObject>>,
    ) -> Result<Arc<RawObject>, PackError> {
        if let Some(hit) = self.cache_get(offset) {
            return Ok(hit);
        }

        if let Some(mem) = self.mem_body() {
            return self.read_at_offset_mem(mem, offset, resolve_ref);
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

    fn read_at_offset_mem(
        &self,
        mem: &[u8],
        offset: u64,
        resolve_ref: &dyn Fn(&Oid) -> Option<Arc<RawObject>>,
    ) -> Result<Arc<RawObject>, PackError> {
        let mut chain: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut cur_off = offset;
        let base_obj: Arc<RawObject> = loop {
            if chain.len() > MAX_DELTA_DEPTH {
                return Err(PackError::BadDelta("delta depth limit exceeded"));
            }
            if let Some(hit) = self.cache_get(cur_off) {
                break hit;
            }
            let pos = usize::try_from(cur_off).map_err(|_| PackError::Truncated)?;
            if pos < HEADER_LEN || pos >= mem.len() {
                return Err(PackError::Truncated);
            }
            let slice = &mem[pos..];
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
                let delta = inflate_slice(&slice[(hdr_len + ofs_len)..], declared)?;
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
                let delta = inflate_slice(&slice[oid_end..], declared)?;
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
            let payload = inflate_slice(&slice[hdr_len..], declared)?;
            let obj = Arc::new(RawObject::new(kind, payload));
            if !chain.is_empty() || kind == ObjectKind::Tree {
                self.cache_put(cur_off, Arc::clone(&obj));
            }
            break obj;
        };

        self.apply_delta_chain(base_obj, chain)
    }

    fn apply_delta_chain(
        &self,
        base_obj: Arc<RawObject>,
        mut chain: Vec<(u64, Vec<u8>)>,
    ) -> Result<Arc<RawObject>, PackError> {
        let mut resolved = base_obj;
        while let Some((entry_off, delta)) = chain.pop() {
            let payload = apply_delta(&resolved.payload, &delta)?;
            resolved = Arc::new(RawObject::new(resolved.kind, payload));
            // Cache intermediate delta bases and trees.
            if !chain.is_empty() || resolved.kind == ObjectKind::Tree {
                self.cache_put(entry_off, Arc::clone(&resolved));
            }
        }
        Ok(resolved)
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
            let mut out = Vec::with_capacity(expected);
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

    fn cache_get(&self, offset: u64) -> Option<Arc<RawObject>> {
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

fn inflate_slice(input: &[u8], declared: u64) -> Result<Vec<u8>, PackError> {
    let expected = usize::try_from(declared).map_err(|_| PackError::SizeOverflow)?;
    PACK_INFLATE.with(|cell| {
        let mut dec = cell.borrow_mut();
        dec.reset(true);
        let mut out = Vec::with_capacity(expected);
        let mut pos = 0usize;
        loop {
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
                .decompress_vec(&input[pos..], &mut out, FlushDecompress::None)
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
                    return Ok(out);
                }
                Status::Ok => {
                    if consumed == 0 && produced == 0 {
                        return Err(PackError::Zlib("truncated or stalled zlib stream".into()));
                    }
                }
                Status::BufError => {
                    if out.len() == out.capacity() {
                        out.reserve(64);
                    } else if consumed == 0 && produced == 0 {
                        return Err(PackError::Zlib("truncated zlib stream".into()));
                    }
                }
            }
        }
    })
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
