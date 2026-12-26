//! `Index` read/write orchestration.

use crate::cache_tree::{CacheTree, TREE_SIGNATURE};
use crate::checksum::{
    append_checksum, checksum_len, object_format, read_and_verify_checksum,
    verify_checksum_precomputed,
};
use crate::entry::{
    IndexEntry, MODE_SPARSE_DIR, cmp_entries, entries_sorted, read_entry_v2_v3, read_entry_v4,
    validate_sparse_dir_entry, write_entry_v2,
};
use crate::error::IndexError;
use crate::extension::{IndexExtension, SDIR_SIGNATURE, read_extensions, write_extensions};
use crate::header::{parse_header, validate_version, write_header};
use arks_oid::OidKind;
use std::fs;
use std::path::Path;

/// Minimum index byte size before spawning a scoped thread to overlap trailer
/// checksum verification with entry parsing.
const PARALLEL_CHECKSUM_MIN_BYTES: usize = 128 * 1024;

/// Parsed `.git/index` (subset of `gitformat-index`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub version: u32,
    pub entries: Vec<IndexEntry>,
    pub extensions: Vec<IndexExtension>,
}

impl Index {
    pub fn read(bytes: &[u8], hash_kind: OidKind) -> Result<Self, IndexError> {
        let (version, count, mut offset) = parse_header(bytes)?;
        validate_version(version)?;
        let csum_len = checksum_len(hash_kind);
        if bytes.len() < offset + csum_len {
            return Err(IndexError::Truncated);
        }
        let csum_start = bytes.len() - csum_len;

        let mut parse_body =
            || -> Result<(Vec<IndexEntry>, Vec<IndexExtension>, usize), IndexError> {
                let mut entries = Vec::with_capacity((count as usize).min(bytes.len() / 40));
                let mut prev_path = String::new();
                for _ in 0..count {
                    let (entry, next) = if version == 4 {
                        read_entry_v4(bytes, offset, &prev_path, hash_kind)?
                    } else {
                        read_entry_v2_v3(bytes, offset, version, hash_kind)?
                    };
                    if entry.mode == MODE_SPARSE_DIR {
                        validate_sparse_dir_entry(&entry)?;
                    }
                    if version == 4 {
                        prev_path = entry.path.clone();
                    }
                    offset = next;
                    entries.push(entry);
                }
                let (extensions, ext_end) = if offset < csum_start {
                    read_extensions(bytes, offset, csum_len)?
                } else {
                    (Vec::new(), offset)
                };
                if entries.iter().any(IndexEntry::is_sparse_dir)
                    && !extensions.iter().any(|e| e.signature == SDIR_SIGNATURE)
                {
                    return Err(IndexError::Corrupt(
                        "sparse directory entry present without sdir extension".into(),
                    ));
                }
                Ok((entries, extensions, ext_end))
            };

        let (entries, extensions) = if bytes.len() >= PARALLEL_CHECKSUM_MIN_BYTES {
            let fmt = object_format(hash_kind);
            let (parsed, digest_res) = std::thread::scope(|s| {
                let hash_handle =
                    s.spawn(move || arks_hash::hash_container_bytes(fmt, &bytes[..csum_start]));
                let parsed = parse_body();
                let digest_res = hash_handle
                    .join()
                    .map_err(|_| IndexError::Corrupt("index checksum thread panicked".into()));
                (parsed, digest_res)
            });
            let (entries, extensions, ext_end) = parsed?;
            let digest = digest_res?;
            verify_checksum_precomputed(bytes, ext_end, hash_kind, digest)?;
            (entries, extensions)
        } else {
            let (entries, extensions, ext_end) = parse_body()?;
            read_and_verify_checksum(bytes, ext_end, hash_kind)?;
            (entries, extensions)
        };

        Ok(Self {
            version,
            entries,
            extensions,
        })
    }

    pub fn read_path(path: &Path, hash_kind: OidKind) -> Result<Self, IndexError> {
        Self::read_at(path, &Self::bytes_at(path)?, hash_kind)
    }

    pub(crate) fn bytes_at(path: &Path) -> Result<Vec<u8>, IndexError> {
        fs::read(path).map_err(|e| IndexError::Io(e.to_string()))
    }

    /// The index in `bytes`, which are those of the file at `path`.
    pub(crate) fn read_at(
        path: &Path,
        bytes: &[u8],
        hash_kind: OidKind,
    ) -> Result<Self, IndexError> {
        Self::read(bytes, hash_kind).map_err(|e| match e {
            IndexError::Io(_) => e,
            other => IndexError::ReadPath {
                path: path.to_path_buf(),
                message: other.to_string(),
            },
        })
    }

    /// Read only the 12-byte `.git/index` header to query entry count without
    /// parsing all entries or hashing the full file.
    pub fn entry_count_path(path: &Path) -> Result<u32, IndexError> {
        use std::io::Read as _;
        let mut f = fs::File::open(path).map_err(|e| IndexError::Io(e.to_string()))?;
        let mut hdr = [0u8; 12];
        f.read_exact(&mut hdr).map_err(|_| IndexError::Truncated)?;
        let (version, count, _) = parse_header(&hdr)?;
        validate_version(version)?;
        Ok(count)
    }

    /// Zero-allocation streaming scan of all entry paths for non-sparse v2/v3 index files.
    ///
    /// Returns `Ok(None)` for v4 indices or sparse indices (any `MODE_SPARSE_DIR`
    /// entry or `SDIR` extension marker) so callers cleanly fall back to [`Self::read_path`].
    /// Callers MUST buffer output and only flush after this function returns `Ok(Some(()))`
    /// so corrupt checksums or sparse-index fallbacks never leak partial paths.
    pub fn visit_paths_v2_v3<E>(
        path: &Path,
        hash_kind: OidKind,
        mut on_path: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<Option<Result<(), E>>, IndexError> {
        let bytes = fs::read(path).map_err(|e| IndexError::Io(e.to_string()))?;
        let (version, count, mut offset) = parse_header(&bytes)?;
        validate_version(version)?;
        if version == 4 {
            return Ok(None);
        }
        let csum_len = checksum_len(hash_kind);
        if bytes.len() < offset + csum_len {
            return Err(IndexError::Truncated);
        }
        let csum_start = bytes.len() - csum_len;
        let oid_len = hash_kind.digest_len();
        let fixed_after_header = 40 + oid_len + 2;

        enum ScanOutcome<E> {
            Sparse,
            Done(usize, Result<(), E>),
        }

        let mut scan_all = || -> Result<ScanOutcome<E>, IndexError> {
            let mut cb_res: Result<(), E> = Ok(());
            for _ in 0..count {
                let entry_start = offset;
                let flags_at = entry_start + 40 + oid_len;
                if bytes.len() < flags_at + 2 {
                    return Err(IndexError::Truncated);
                }
                let mode = u32::from_be_bytes([
                    bytes[entry_start + 24],
                    bytes[entry_start + 25],
                    bytes[entry_start + 26],
                    bytes[entry_start + 27],
                ]);
                if mode == MODE_SPARSE_DIR {
                    return Ok(ScanOutcome::Sparse);
                }
                let flags = u16::from_be_bytes([bytes[flags_at], bytes[flags_at + 1]]);
                let mut r = entry_start + fixed_after_header;
                if flags & crate::entry::CE_EXTENDED != 0 {
                    if version < 3 {
                        return Err(IndexError::Corrupt(
                            "extended flags in index version < 3".into(),
                        ));
                    }
                    if bytes.len() < r + 2 {
                        return Err(IndexError::Truncated);
                    }
                    r += 2;
                }
                let name_len = (flags & crate::entry::CE_NAMEMASK) as usize;
                let path_slice = if name_len < crate::entry::CE_NAMEMASK as usize {
                    if bytes.len() < r + name_len + 1 {
                        return Err(IndexError::Truncated);
                    }
                    if bytes[r + name_len] != 0 {
                        return Err(IndexError::Corrupt("missing path NUL".into()));
                    }
                    let slice = &bytes[r..r + name_len];
                    if slice.contains(&0) {
                        return Err(IndexError::PathNul);
                    }
                    slice
                } else {
                    // gitformat-index: name_len == 0x0fff signals path >= 4095 bytes; scan to NUL.
                    let rest = &bytes[r..];
                    let nul = rest
                        .iter()
                        .position(|&b| b == 0)
                        .ok_or(IndexError::Truncated)?;
                    &rest[..nul]
                };
                if cb_res.is_ok() {
                    cb_res = on_path(path_slice);
                }
                let consumed = (r + path_slice.len() + 1) - entry_start;
                let pad = (8 - (consumed % 8)) % 8;
                let next = entry_start + consumed + pad;
                if bytes.len() < next {
                    return Err(IndexError::Truncated);
                }
                offset = next;
            }
            let (ext_end, has_sdir) = if offset < csum_start {
                crate::extension::validate_extensions(&bytes, offset, csum_len)?
            } else {
                (offset, false)
            };
            if has_sdir {
                return Ok(ScanOutcome::Sparse);
            }
            Ok(ScanOutcome::Done(ext_end, cb_res))
        };

        // Read-only path visitors (`ls-files`, `grep`) validate header, entry
        // framing, NUL terminators, extension signatures/bounds, and exact
        // trailing checksum length without re-hashing the full index file,
        // matching stock Git's read-only index path (`read-cache.c`).
        // Full `Index::read` / `Index::read_path` retain full trailer verification.
        let ScanOutcome::Done(ext_end, cb_res) = scan_all()? else {
            return Ok(None);
        };
        if ext_end + csum_len != bytes.len() {
            return Err(IndexError::Truncated);
        }
        Ok(Some(cb_res))
    }

    /// Decode the optional `TREE` cache-tree extension if present and well-formed.
    pub fn cache_tree(&self, hash_kind: OidKind) -> Option<CacheTree> {
        let ext = self
            .extensions
            .iter()
            .find(|e| e.signature == TREE_SIGNATURE)?;
        CacheTree::decode(&ext.data, hash_kind).ok()
    }

    pub fn write(&self, hash_kind: OidKind) -> Result<Vec<u8>, IndexError> {
        self.write_with_cache_tree(hash_kind, None)
    }

    /// Serialize the index, optionally attaching a freshly validated `TREE`
    /// cache-tree extension (callers MUST only supply a `CacheTree` built for
    /// this exact `entries` slice).
    pub fn write_with_cache_tree(
        &self,
        hash_kind: OidKind,
        cache_tree: Option<&CacheTree>,
    ) -> Result<Vec<u8>, IndexError> {
        if !entries_sorted(&self.entries) {
            return Err(IndexError::UnsortedEntries);
        }
        if let Some(e) = self.entries.iter().find(|e| e.oid.kind() != hash_kind) {
            return Err(IndexError::Corrupt(format!(
                "entry {:?} has an object name of another format",
                e.path
            )));
        }
        for entry in &self.entries {
            if entry.mode == MODE_SPARSE_DIR {
                validate_sparse_dir_entry(entry)?;
            }
        }
        if self
            .extensions
            .iter()
            .any(|e| e.signature == SDIR_SIGNATURE && !e.data.is_empty())
        {
            return Err(IndexError::Corrupt(
                "SDIR sparse-directory extension must have zero payload bytes".into(),
            ));
        }
        let is_sparse = self.is_sparse();
        // gitformat-index: CE_EXTENDED / long names / sparse indices require version >= 3.
        // Upgrade a v2 index automatically when entries need extended flags or SDIR.
        let needs_extended = is_sparse
            || self.entries.iter().any(|e| {
                e.flags_extended.is_some() || e.path.len() >= crate::entry::CE_NAMEMASK as usize
            });
        let write_version = if self.version >= 4 {
            self.version
        } else if needs_extended || self.version >= 3 {
            3
        } else {
            2
        };
        let mut buf = Vec::with_capacity(12 + self.entries.len() * 96 + 128);
        write_header(&mut buf, write_version, self.entries.len() as u32);
        let mut prev = "";
        for entry in &self.entries {
            write_entry_v2(&mut buf, entry, hash_kind, write_version, prev)?;
            prev = &entry.path;
        }
        let mut safe: Vec<IndexExtension> = self
            .extensions
            .iter()
            .filter(|e| crate::extension::is_passthrough_safe(&e.signature))
            .cloned()
            .collect();
        if let Some(ct) = cache_tree {
            safe.push(ct.to_extension(hash_kind)?);
        }
        if is_sparse {
            safe.push(IndexExtension {
                signature: SDIR_SIGNATURE,
                data: Vec::new(),
            });
        }
        write_extensions(&mut buf, &safe);
        append_checksum(&mut buf, hash_kind);
        Ok(buf)
    }

    /// [`Self::write_path_checked`] without a way to compare a file: every
    /// young entry taken over gets the size 0.
    pub fn write_path(&self, path: &Path, hash_kind: OidKind) -> Result<(), IndexError> {
        self.write_path_with_cache_tree(path, hash_kind, None)
    }

    /// As [`Self::write_path`], with a `TREE` extension for these entries.
    pub fn write_path_with_cache_tree(
        &self,
        path: &Path,
        hash_kind: OidKind,
        cache_tree: Option<&CacheTree>,
    ) -> Result<(), IndexError> {
        self.write_path_checked(path, hash_kind, cache_tree, &|_| false)
    }
}

/// Sort entries in place (`memcmp` path order, then stage).
pub fn sort_entries(entries: &mut [IndexEntry]) {
    entries.sort_by(cmp_entries);
}
