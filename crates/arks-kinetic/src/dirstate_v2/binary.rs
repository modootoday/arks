//! Versioned SHA-256 checksum-verified binary codec (`ARKSDIR2`) and zero-copy view
//! for [`DirstateV2`].

use super::{
    CachedBlobEntry, DirMerkleNode, DirstateEntryKind, DirstateV2, FileStatRecord,
    validate_dirstate_workspace_id,
};
use crate::atomic::read_file_if_exists_retrying;
use crate::error::KineticError;
use crate::format::workspaces_dir;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

const BINARY_HEADER_LEN: usize = 104;
const BINARY_CHECKSUM_LEN: usize = 32;
const FLAG_ROOT_MERKLE_PRESENT: u16 = 1 << 0;
const MAX_TREE_DEPTH: usize = 512;
const MAX_COLLECTION_ITEMS: usize = 10_000_000;
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;

impl DirstateV2 {
    /// Encode this `DirstateV2` into the versioned, SHA-256 checksum-verified binary format (`ARKSDIR2`).
    pub fn to_binary(&self) -> Result<Vec<u8>, KineticError> {
        if self.version > Self::FORMAT_VERSION {
            return Err(KineticError::InvalidFormat(format!(
                "unsupported dirstate-v2 format version {} (max supported {})",
                self.version,
                Self::FORMAT_VERSION
            )));
        }
        let total_file_count = self.root.file_count() as u64;
        let (flags, root_merkle_raw) = match decode_hex_fixed::<32>(&self.root.merkle_hash) {
            Some(raw) => (FLAG_ROOT_MERKLE_PRESENT, raw),
            None => (0u16, [0u8; 32]),
        };

        let est_entries = self.root.file_count().saturating_add(self.blob_cache.len());
        let cap = BINARY_HEADER_LEN
            .saturating_add(est_entries.saturating_mul(128))
            .saturating_add(BINARY_CHECKSUM_LEN)
            .min(64 * 1024 * 1024);
        let mut buf = Vec::with_capacity(cap);

        buf.extend_from_slice(Self::BINARY_MAGIC);
        buf.extend_from_slice(&Self::BINARY_CONTAINER_VERSION.to_le_bytes());
        buf.extend_from_slice(&flags.to_le_bytes());
        buf.extend_from_slice(&self.version.to_le_bytes());
        buf.extend_from_slice(&self.scan_ts_ns.to_le_bytes());
        buf.extend_from_slice(&self.racy_window_ns.to_le_bytes());
        buf.extend_from_slice(&self.blob_scan_ts_ns.to_le_bytes());
        buf.extend_from_slice(&total_file_count.to_le_bytes());
        buf.extend_from_slice(&root_merkle_raw);

        encode_dir_node(&mut buf, &self.root, 0)?;
        encode_blob_cache(&mut buf, &self.blob_cache)?;

        let digest = Sha256::digest(&buf);
        buf.extend_from_slice(&digest);
        Ok(buf)
    }

    /// Decode a `DirstateV2` from the versioned binary format (`ARKSDIR2`), strictly validating
    /// magic, bounds, schema version, structural consistency, and the trailing SHA-256 checksum.
    pub fn from_binary(bytes: &[u8]) -> Result<Self, KineticError> {
        let header = validate_binary_header(bytes)?;
        let body = &bytes[BINARY_HEADER_LEN..bytes.len() - BINARY_CHECKSUM_LEN];
        let mut reader = BinReader::new(body);

        let root = decode_dir_node(&mut reader, 0)?;
        let blob_cache = decode_blob_cache(&mut reader)?;
        if reader.remaining() != 0 {
            return Err(KineticError::InvalidFormat(format!(
                "trailing {} unexpected byte(s) in dirstate-v2 binary payload",
                reader.remaining()
            )));
        }

        let actual_count = root.file_count() as u64;
        if actual_count != header.total_file_count {
            return Err(KineticError::InvalidFormat(format!(
                "dirstate-v2 header file count {} does not match decoded tree count {}",
                header.total_file_count, actual_count
            )));
        }
        if (header.flags & FLAG_ROOT_MERKLE_PRESENT) != 0 {
            let expected_hex = encode_lower_hex(&header.root_merkle_raw);
            if root.merkle_hash != expected_hex {
                return Err(KineticError::InvalidFormat(
                    "dirstate-v2 header root merkle hash does not match decoded root node".into(),
                ));
            }
        } else if decode_hex_fixed::<32>(&root.merkle_hash).is_some() {
            return Err(KineticError::InvalidFormat(
                "dirstate-v2 header omitted root merkle hash flag for populated merkle root".into(),
            ));
        }

        Ok(Self {
            version: header.version,
            scan_ts_ns: header.scan_ts_ns,
            racy_window_ns: header.racy_window_ns,
            root,
            blob_scan_ts_ns: header.blob_scan_ts_ns,
            blob_cache,
        })
    }

    /// Decode a `DirstateV2` from either binary (`ARKSDIR2`) or legacy JSON bytes.
    ///
    /// Rejects corrupt data, truncated files, tampered checksums, and unsupported future versions
    /// fail-closed.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, KineticError> {
        if bytes.starts_with(Self::BINARY_MAGIC) {
            Self::from_binary(bytes)
        } else {
            Self::from_json_bytes(bytes)
        }
    }

    /// Decode legacy JSON-encoded `DirstateV2` bytes, failing closed on corrupt JSON or
    /// unsupported future schema versions.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, KineticError> {
        let ds: Self = serde_json::from_slice(bytes)?;
        if ds.version > Self::FORMAT_VERSION {
            return Err(KineticError::InvalidFormat(format!(
                "unsupported dirstate-v2 format version {} (max supported {})",
                ds.version,
                Self::FORMAT_VERSION
            )));
        }
        Ok(ds)
    }
}

/// Safe bounded-slice view over a verified binary `DirstateV2` (`ARKSDIR2`) buffer.
///
/// Validates magic, container/schema version, flags, and the trailing SHA-256 checksum once on
/// construction, then reads header metadata in `O(1)` without full deserialization.
#[derive(Debug, Clone)]
pub struct DirstateV2View {
    buf: Arc<[u8]>,
}

impl DirstateV2View {
    /// Validate `bytes` (magic, header fields, and trailing SHA-256 checksum) and return a
    /// bounded zero-copy view without deserializing the directory tree.
    pub fn from_bytes(bytes: impl Into<Arc<[u8]>>) -> Result<Self, KineticError> {
        let buf: Arc<[u8]> = bytes.into();
        let _ = validate_binary_header(&buf)?;
        Ok(Self { buf })
    }

    /// Open `.git/arks/kinetic/workspaces/<ws_id>.dirstate.bin` as a verified view if present.
    pub fn open(common_dir: &Path, workspace_id: &str) -> Result<Option<Self>, KineticError> {
        validate_dirstate_workspace_id(workspace_id)?;
        let bin_path = workspaces_dir(common_dir).join(format!("{workspace_id}.dirstate.bin"));
        let Some(bytes) = read_file_if_exists_retrying(&bin_path)? else {
            return Ok(None);
        };
        Ok(Some(Self::from_bytes(bytes)?))
    }

    /// Schema version stored in the fixed header (`<= DirstateV2::FORMAT_VERSION`).
    pub fn version(&self) -> u32 {
        read_u32_le(&self.buf, 12)
    }

    /// Full Merkle tree scan timestamp watermark in Unix nanoseconds.
    pub fn scan_ts_ns(&self) -> u128 {
        read_u128_le(&self.buf, 16)
    }

    /// Configured racy-git smudge window in nanoseconds.
    pub fn racy_window_ns(&self) -> u128 {
        read_u128_le(&self.buf, 32)
    }

    /// Snapshot blob-cache scan timestamp watermark in Unix nanoseconds.
    pub fn blob_scan_ts_ns(&self) -> u128 {
        read_u128_le(&self.buf, 48)
    }

    /// Total number of cached entries across `root` (stored in the fixed header).
    pub fn file_count(&self) -> usize {
        usize::try_from(read_u64_le(&self.buf, 64)).unwrap_or(usize::MAX)
    }

    /// Root Merkle hash hex string (`""` if the root node has not been hashed yet).
    pub fn root_merkle_hash(&self) -> String {
        let flags = read_u16_le(&self.buf, 10);
        if (flags & FLAG_ROOT_MERKLE_PRESENT) == 0 {
            return String::new();
        }
        match self.buf.get(72..104) {
            Some(raw) => encode_lower_hex(raw),
            None => String::new(),
        }
    }

    /// Underlying verified binary bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    /// Fully decode this verified buffer into an owned [`DirstateV2`].
    pub fn decode_full(&self) -> Result<DirstateV2, KineticError> {
        DirstateV2::from_binary(&self.buf)
    }
}

struct ParsedBinaryHeader {
    flags: u16,
    version: u32,
    scan_ts_ns: u128,
    racy_window_ns: u128,
    blob_scan_ts_ns: u128,
    total_file_count: u64,
    root_merkle_raw: [u8; 32],
}

fn validate_binary_header(bytes: &[u8]) -> Result<ParsedBinaryHeader, KineticError> {
    if bytes.len() < BINARY_HEADER_LEN + BINARY_CHECKSUM_LEN {
        return Err(KineticError::InvalidFormat(format!(
            "truncated dirstate-v2 binary ({} bytes, minimum {})",
            bytes.len(),
            BINARY_HEADER_LEN + BINARY_CHECKSUM_LEN
        )));
    }
    if bytes.get(0..8) != Some(DirstateV2::BINARY_MAGIC.as_slice()) {
        return Err(KineticError::InvalidFormat(
            "invalid dirstate-v2 binary magic header".into(),
        ));
    }

    let payload_end = bytes.len() - BINARY_CHECKSUM_LEN;
    let payload = &bytes[..payload_end];
    let stored_checksum = &bytes[payload_end..];
    let actual_checksum = Sha256::digest(payload);
    if actual_checksum.as_slice() != stored_checksum {
        return Err(KineticError::InvalidFormat(
            "dirstate-v2 binary SHA-256 checksum mismatch".into(),
        ));
    }

    let container_version = read_u16_le(bytes, 8);
    if container_version != DirstateV2::BINARY_CONTAINER_VERSION {
        return Err(KineticError::InvalidFormat(format!(
            "unsupported dirstate-v2 binary container version {container_version} (expected {})",
            DirstateV2::BINARY_CONTAINER_VERSION
        )));
    }
    let flags = read_u16_le(bytes, 10);
    if (flags & !FLAG_ROOT_MERKLE_PRESENT) != 0 {
        return Err(KineticError::InvalidFormat(format!(
            "unsupported dirstate-v2 binary flags {flags:#06x}"
        )));
    }
    let version = read_u32_le(bytes, 12);
    if version > DirstateV2::FORMAT_VERSION {
        return Err(KineticError::InvalidFormat(format!(
            "unsupported dirstate-v2 format version {version} (max supported {})",
            DirstateV2::FORMAT_VERSION
        )));
    }

    let scan_ts_ns = read_u128_le(bytes, 16);
    let racy_window_ns = read_u128_le(bytes, 32);
    let blob_scan_ts_ns = read_u128_le(bytes, 48);
    let total_file_count = read_u64_le(bytes, 64);
    let mut root_merkle_raw = [0u8; 32];
    if let Some(slice) = bytes.get(72..104) {
        root_merkle_raw.copy_from_slice(slice);
    }
    if (flags & FLAG_ROOT_MERKLE_PRESENT) == 0 && root_merkle_raw != [0u8; 32] {
        return Err(KineticError::InvalidFormat(
            "non-zero root merkle bytes in dirstate-v2 header when merkle flag is unset".into(),
        ));
    }

    Ok(ParsedBinaryHeader {
        flags,
        version,
        scan_ts_ns,
        racy_window_ns,
        blob_scan_ts_ns,
        total_file_count,
        root_merkle_raw,
    })
}

fn read_u16_le(buf: &[u8], offset: usize) -> u16 {
    let Some(slice) = buf.get(offset..offset + 2) else {
        return 0;
    };
    let mut arr = [0u8; 2];
    arr.copy_from_slice(slice);
    u16::from_le_bytes(arr)
}

fn read_u32_le(buf: &[u8], offset: usize) -> u32 {
    let Some(slice) = buf.get(offset..offset + 4) else {
        return 0;
    };
    let mut arr = [0u8; 4];
    arr.copy_from_slice(slice);
    u32::from_le_bytes(arr)
}

fn read_u64_le(buf: &[u8], offset: usize) -> u64 {
    let Some(slice) = buf.get(offset..offset + 8) else {
        return 0;
    };
    let mut arr = [0u8; 8];
    arr.copy_from_slice(slice);
    u64::from_le_bytes(arr)
}

fn read_u128_le(buf: &[u8], offset: usize) -> u128 {
    let Some(slice) = buf.get(offset..offset + 16) else {
        return 0;
    };
    let mut arr = [0u8; 16];
    arr.copy_from_slice(slice);
    u128::from_le_bytes(arr)
}

fn encode_kind_flags(kind: DirstateEntryKind, executable: bool) -> u8 {
    let kind_bits = match kind {
        DirstateEntryKind::Regular => 0u8,
        DirstateEntryKind::Symlink => 1u8,
        DirstateEntryKind::Gitlink => 2u8,
    };
    kind_bits | if executable { 0x04 } else { 0x00 }
}

fn decode_kind_flags(byte: u8) -> Result<(DirstateEntryKind, bool), KineticError> {
    if (byte & !0x07) != 0 {
        return Err(KineticError::InvalidFormat(format!(
            "invalid dirstate-v2 entry kind/flags byte {byte:#04x}"
        )));
    }
    let kind = match byte & 0x03 {
        0 => DirstateEntryKind::Regular,
        1 => DirstateEntryKind::Symlink,
        2 => DirstateEntryKind::Gitlink,
        other => {
            return Err(KineticError::InvalidFormat(format!(
                "unknown dirstate-v2 entry kind tag {other}"
            )));
        }
    };
    Ok((kind, (byte & 0x04) != 0))
}

fn hex_nibble_lower(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn decode_hex_fixed<const N: usize>(s: &str) -> Option<[u8; N]> {
    let raw = s.as_bytes();
    if raw.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (dst, &[hi_b, lo_b]) in out.iter_mut().zip(raw.as_chunks::<2>().0) {
        let hi = hex_nibble_lower(hi_b)?;
        let lo = hex_nibble_lower(lo_b)?;
        *dst = (hi << 4) | lo;
    }
    Some(out)
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn write_len_prefixed_str(out: &mut Vec<u8>, s: &str) -> Result<(), KineticError> {
    if s.len() > MAX_STRING_BYTES {
        return Err(KineticError::InvalidFormat(format!(
            "dirstate-v2 string length {} exceeds limit {}",
            s.len(),
            MAX_STRING_BYTES
        )));
    }
    let len = u32::try_from(s.len())
        .map_err(|_| KineticError::InvalidFormat("dirstate-v2 string length overflow".into()))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn encode_hash_field(out: &mut Vec<u8>, s: &str) -> Result<(), KineticError> {
    if s.is_empty() {
        out.push(0);
    } else if let Some(raw32) = decode_hex_fixed::<32>(s) {
        out.push(1);
        out.extend_from_slice(&raw32);
    } else if let Some(raw20) = decode_hex_fixed::<20>(s) {
        out.push(2);
        out.extend_from_slice(&raw20);
    } else {
        out.push(3);
        write_len_prefixed_str(out, s)?;
    }
    Ok(())
}

fn encode_dir_node(
    out: &mut Vec<u8>,
    node: &DirMerkleNode,
    depth: usize,
) -> Result<(), KineticError> {
    if depth > MAX_TREE_DEPTH {
        return Err(KineticError::InvalidFormat(format!(
            "dirstate-v2 directory nesting exceeds max depth {MAX_TREE_DEPTH}"
        )));
    }
    out.extend_from_slice(&node.dir_mtime_ns.to_le_bytes());
    encode_hash_field(out, &node.merkle_hash)?;

    let file_count = u32::try_from(node.files.len())
        .map_err(|_| KineticError::InvalidFormat("dirstate-v2 file count overflow".into()))?;
    out.extend_from_slice(&file_count.to_le_bytes());
    for (name, rec) in &node.files {
        write_len_prefixed_str(out, name)?;
        out.extend_from_slice(&rec.size.to_le_bytes());
        out.extend_from_slice(&rec.mtime_ns.to_le_bytes());
        out.extend_from_slice(&rec.ctime_ns.to_le_bytes());
        out.extend_from_slice(&rec.ino.to_le_bytes());
        out.extend_from_slice(&rec.dev.to_le_bytes());
        out.push(encode_kind_flags(rec.kind, rec.executable));
        encode_hash_field(out, &rec.sha256)?;
    }

    let subdir_count = u32::try_from(node.subdirs.len())
        .map_err(|_| KineticError::InvalidFormat("dirstate-v2 subdir count overflow".into()))?;
    out.extend_from_slice(&subdir_count.to_le_bytes());
    for (name, sub) in &node.subdirs {
        write_len_prefixed_str(out, name)?;
        encode_dir_node(out, sub, depth + 1)?;
    }
    Ok(())
}

fn encode_blob_cache(
    out: &mut Vec<u8>,
    cache: &BTreeMap<String, CachedBlobEntry>,
) -> Result<(), KineticError> {
    let count = u32::try_from(cache.len())
        .map_err(|_| KineticError::InvalidFormat("dirstate-v2 blob cache count overflow".into()))?;
    out.extend_from_slice(&count.to_le_bytes());
    for (rel_path, entry) in cache {
        write_len_prefixed_str(out, rel_path)?;
        encode_hash_field(out, &entry.oid_hex)?;
        out.extend_from_slice(&entry.mode.to_le_bytes());
        out.extend_from_slice(&entry.policy_fp.to_le_bytes());
        out.extend_from_slice(&entry.size.to_le_bytes());
        out.extend_from_slice(&entry.mtime_ns.to_le_bytes());
        out.extend_from_slice(&entry.ctime_ns.to_le_bytes());
        out.extend_from_slice(&entry.ino.to_le_bytes());
        out.extend_from_slice(&entry.dev.to_le_bytes());
        out.push(encode_kind_flags(entry.kind, entry.executable));
    }
    Ok(())
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], KineticError> {
        let end = self.pos.checked_add(len).ok_or_else(|| {
            KineticError::InvalidFormat("dirstate-v2 binary offset overflow".into())
        })?;
        let slice = self.data.get(self.pos..end).ok_or_else(|| {
            KineticError::InvalidFormat("unexpected EOF in dirstate-v2 binary payload".into())
        })?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, KineticError> {
        let slice = self.read_exact(1)?;
        Ok(slice[0])
    }

    fn read_u32(&mut self) -> Result<u32, KineticError> {
        let slice = self.read_exact(4)?;
        let mut arr = [0u8; 4];
        arr.copy_from_slice(slice);
        Ok(u32::from_le_bytes(arr))
    }

    fn read_u64(&mut self) -> Result<u64, KineticError> {
        let slice = self.read_exact(8)?;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(slice);
        Ok(u64::from_le_bytes(arr))
    }

    fn read_u128(&mut self) -> Result<u128, KineticError> {
        let slice = self.read_exact(16)?;
        let mut arr = [0u8; 16];
        arr.copy_from_slice(slice);
        Ok(u128::from_le_bytes(arr))
    }

    fn read_string(&mut self) -> Result<String, KineticError> {
        let len = self.read_u32()? as usize;
        if len > MAX_STRING_BYTES || len > self.remaining() {
            return Err(KineticError::InvalidFormat(format!(
                "invalid dirstate-v2 string length {len}"
            )));
        }
        let bytes = self.read_exact(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| KineticError::InvalidFormat("invalid UTF-8 in dirstate-v2 binary".into()))
    }
}

fn decode_hash_field(reader: &mut BinReader<'_>) -> Result<String, KineticError> {
    match reader.read_u8()? {
        0 => Ok(String::new()),
        1 => Ok(encode_lower_hex(reader.read_exact(32)?)),
        2 => Ok(encode_lower_hex(reader.read_exact(20)?)),
        3 => reader.read_string(),
        other => Err(KineticError::InvalidFormat(format!(
            "invalid dirstate-v2 hash encoding tag {other}"
        ))),
    }
}

fn decode_dir_node(
    reader: &mut BinReader<'_>,
    depth: usize,
) -> Result<DirMerkleNode, KineticError> {
    if depth > MAX_TREE_DEPTH {
        return Err(KineticError::InvalidFormat(format!(
            "dirstate-v2 binary nesting exceeds max depth {MAX_TREE_DEPTH}"
        )));
    }
    let dir_mtime_ns = reader.read_u128()?;
    let merkle_hash = decode_hash_field(reader)?;

    let file_count = reader.read_u32()? as usize;
    if file_count > MAX_COLLECTION_ITEMS {
        return Err(KineticError::InvalidFormat(format!(
            "dirstate-v2 binary file count {file_count} exceeds limit"
        )));
    }
    let mut files = BTreeMap::new();
    for _ in 0..file_count {
        let name = reader.read_string()?;
        let size = reader.read_u64()?;
        let mtime_ns = reader.read_u128()?;
        let ctime_ns = reader.read_u128()?;
        let ino = reader.read_u64()?;
        let dev = reader.read_u64()?;
        let (kind, executable) = decode_kind_flags(reader.read_u8()?)?;
        let sha256 = decode_hash_field(reader)?;
        if files
            .insert(
                name,
                FileStatRecord {
                    size,
                    mtime_ns,
                    ctime_ns,
                    ino,
                    dev,
                    kind,
                    sha256,
                    executable,
                },
            )
            .is_some()
        {
            return Err(KineticError::InvalidFormat(
                "duplicate file entry in dirstate-v2 binary".into(),
            ));
        }
    }

    let subdir_count = reader.read_u32()? as usize;
    if subdir_count > MAX_COLLECTION_ITEMS {
        return Err(KineticError::InvalidFormat(format!(
            "dirstate-v2 binary subdir count {subdir_count} exceeds limit"
        )));
    }
    let mut subdirs = BTreeMap::new();
    for _ in 0..subdir_count {
        let name = reader.read_string()?;
        let sub = decode_dir_node(reader, depth + 1)?;
        if subdirs.insert(name, sub).is_some() {
            return Err(KineticError::InvalidFormat(
                "duplicate subdir entry in dirstate-v2 binary".into(),
            ));
        }
    }

    Ok(DirMerkleNode {
        dir_mtime_ns,
        merkle_hash,
        files,
        subdirs,
    })
}

fn decode_blob_cache(
    reader: &mut BinReader<'_>,
) -> Result<BTreeMap<String, CachedBlobEntry>, KineticError> {
    let count = reader.read_u32()? as usize;
    if count > MAX_COLLECTION_ITEMS {
        return Err(KineticError::InvalidFormat(format!(
            "dirstate-v2 binary blob cache count {count} exceeds limit"
        )));
    }
    let mut cache = BTreeMap::new();
    for _ in 0..count {
        let rel_path = reader.read_string()?;
        let oid_hex = decode_hash_field(reader)?;
        let mode = reader.read_u32()?;
        let policy_fp = reader.read_u64()?;
        let size = reader.read_u64()?;
        let mtime_ns = reader.read_u128()?;
        let ctime_ns = reader.read_u128()?;
        let ino = reader.read_u64()?;
        let dev = reader.read_u64()?;
        let (kind, executable) = decode_kind_flags(reader.read_u8()?)?;
        if cache
            .insert(
                rel_path,
                CachedBlobEntry {
                    oid_hex,
                    mode,
                    policy_fp,
                    size,
                    mtime_ns,
                    ctime_ns,
                    ino,
                    dev,
                    kind,
                    executable,
                },
            )
            .is_some()
        {
            return Err(KineticError::InvalidFormat(
                "duplicate blob_cache entry in dirstate-v2 binary".into(),
            ));
        }
    }
    Ok(cache)
}
