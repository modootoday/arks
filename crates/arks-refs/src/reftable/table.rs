//! Single immutable Git Reftable `.ref` file reader and writer (v1 & v2).
//!
//! Primary reference: Git `Documentation/technical/reftable.txt`
//! (§Header, §Ref block, §Index block, §Log block, §Footer).

use crate::RefsError;
use crate::reftable::block::{
    BLOCK_TYPE_INDEX, BLOCK_TYPE_LOG, BLOCK_TYPE_REF, BlockWriter, Encoded, LogRecord, RefRecord,
    decode_index_block, decode_log_block, decode_ref_block, encode_log, encode_ref,
    read_block_header, seek_ref_in_block,
};
use crate::reftable::varint::put_var_int;
use arks_oid::OidKind;

pub const MAGIC: &[u8; 4] = b"REFT";
pub const DEFAULT_BLOCK_SIZE: u32 = 4096;

/// Header metadata shared between header and footer of a `.ref` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableHeader {
    pub version: u8,
    pub block_size: u32,
    pub min_update_index: u64,
    pub max_update_index: u64,
    pub oid_kind: OidKind,
}

impl TableHeader {
    pub fn header_size(&self) -> usize {
        if self.version == 2 { 28 } else { 24 }
    }

    pub fn footer_size(&self) -> usize {
        if self.version == 2 { 72 } else { 68 }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.header_size());
        out.extend_from_slice(MAGIC);
        out.push(self.version);
        out.push(((self.block_size >> 16) & 0xff) as u8);
        out.push(((self.block_size >> 8) & 0xff) as u8);
        out.push((self.block_size & 0xff) as u8);
        out.extend_from_slice(&self.min_update_index.to_be_bytes());
        out.extend_from_slice(&self.max_update_index.to_be_bytes());
        if self.version == 2 {
            match self.oid_kind {
                OidKind::Sha1 => out.extend_from_slice(b"sha1"),
                OidKind::Sha256 => out.extend_from_slice(b"s256"),
            }
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, RefsError> {
        if buf.len() < 24 || &buf[..4] != MAGIC {
            return Err(RefsError::Corrupt(
                "reftable: missing REFT magic or truncated header".into(),
            ));
        }
        let version = buf[4];
        if version != 1 && version != 2 {
            return Err(RefsError::Corrupt(format!(
                "reftable: unsupported format version {version}"
            )));
        }
        let block_size = ((buf[5] as u32) << 16) | ((buf[6] as u32) << 8) | (buf[7] as u32);
        let read_be_u64 = |slice: &[u8]| -> Result<u64, RefsError> {
            let arr: [u8; 8] = slice
                .try_into()
                .map_err(|_| RefsError::Corrupt("reftable: truncated u64 header field".into()))?;
            Ok(u64::from_be_bytes(arr))
        };
        let min_update_index = read_be_u64(&buf[8..16])?;
        let max_update_index = read_be_u64(&buf[16..24])?;
        let oid_kind = if version == 2 {
            if buf.len() < 28 {
                return Err(RefsError::Corrupt("reftable: truncated v2 header".into()));
            }
            match &buf[24..28] {
                b"sha1" => OidKind::Sha1,
                b"s256" => OidKind::Sha256,
                other => {
                    return Err(RefsError::Corrupt(format!(
                        "reftable: unknown v2 hash_id {other:?}"
                    )));
                }
            }
        } else {
            OidKind::Sha1
        };
        Ok(Self {
            version,
            block_size,
            min_update_index,
            max_update_index,
            oid_kind,
        })
    }
}

/// Footer metadata including section offsets and verified CRC-32.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableFooter {
    pub header: TableHeader,
    pub ref_index_position: u64,
    pub obj_position: u64,
    pub obj_id_len: u8,
    pub obj_index_position: u64,
    pub log_position: u64,
    pub log_index_position: u64,
    pub crc32: u32,
}

/// Records in blocks that are not longer than `limit`, but for one record that is.
fn fill(
    block_type: u8,
    file_header: usize,
    limit: usize,
    records: impl Iterator<Item = Result<Encoded, RefsError>>,
) -> Result<Vec<BlockWriter>, RefsError> {
    let mut full = Vec::new();
    let mut block = BlockWriter::new(block_type, file_header, limit);
    for record in records {
        let (key, value_type, value) = record?;
        if !block.add(&key, value_type, &value) {
            full.push(block);
            block = BlockWriter::new(block_type, 0, limit);
            block.add(&key, value_type, &value);
        }
    }
    full.push(block);
    Ok(full)
}

/// Add the index of the blocks with these last keys and places: its position. Where one block is
/// not enough, the next level names the blocks of this one. The format permits one long block
/// instead, but git 2.56.1 lists no ref at all then. Nothing when two keys fit no block.
fn add_index(
    out: &mut Vec<u8>,
    mut places: Vec<(Vec<u8>, u64)>,
    limit: usize,
    aligned: bool,
) -> Result<Option<u64>, RefsError> {
    loop {
        let records = places.iter().map(|(key, place)| {
            let mut value = Vec::new();
            put_var_int(&mut value, *place);
            Ok((key.clone(), 0, value))
        });
        let blocks = fill(BLOCK_TYPE_INDEX, 0, limit, records)?;
        if blocks.len() == places.len() {
            return Ok(None);
        }
        let mut level = Vec::with_capacity(blocks.len());
        for block in blocks {
            if aligned {
                align(out, limit);
            }
            level.push((block.last_key().to_vec(), out.len() as u64));
            out.extend_from_slice(&block.finish()?);
        }
        if let [(_, root)] = level[..] {
            return Ok(Some(root));
        }
        places = level;
    }
}

fn align(out: &mut Vec<u8>, block_size: usize) {
    out.resize(out.len().next_multiple_of(block_size), 0);
}

/// Write a complete immutable `.ref` table from sorted `RefRecord`s and optional `LogRecord`s.
///
/// The header names the block size, and no ref block is longer: a reader takes one that is for
/// corrupt. A single ref that needs more makes the block size of its table larger.
pub fn write_table(
    refs: &[RefRecord],
    logs: &[LogRecord],
    min_update_index: u64,
    max_update_index: u64,
    oid_kind: OidKind,
    block_size: u32,
) -> Result<Vec<u8>, RefsError> {
    let version = if oid_kind == OidKind::Sha256 { 2 } else { 1 };
    let mut header = TableHeader {
        version,
        block_size: if block_size == 0 {
            DEFAULT_BLOCK_SIZE
        } else {
            block_size
        },
        min_update_index,
        max_update_index,
        oid_kind,
    };
    let header_len = header.header_size();
    let ref_blocks = loop {
        let limit = header.block_size as usize;
        let records = refs.iter().map(|r| encode_ref(r, min_update_index));
        let blocks = fill(BLOCK_TYPE_REF, header_len, limit, records)?;
        let longest = blocks.iter().map(BlockWriter::block_len).max().unwrap_or(0);
        // A block of the index names two blocks at least.
        let key = blocks.iter().map(|b| b.last_key().len()).max().unwrap_or(0);
        let longest = longest.max(if blocks.len() > 1 { 2 * key + 64 } else { 0 });
        if longest <= limit {
            break blocks;
        }
        if longest > 0x00ff_ffff {
            return Err(RefsError::TooLarge);
        }
        header.block_size = longest.next_power_of_two().min(0x00ff_ffff) as u32;
    };
    let bs = header.block_size as usize;

    let mut out = header.encode();
    let mut ref_index_position: u64 = 0;
    if !refs.is_empty() {
        let mut places = Vec::with_capacity(ref_blocks.len());
        for (idx, block) in ref_blocks.into_iter().enumerate() {
            // The first block starts with the header of the file.
            let place = if idx == 0 {
                0
            } else {
                align(&mut out, bs);
                out.len() as u64
            };
            places.push((block.last_key().to_vec(), place));
            out.extend_from_slice(&block.finish()?);
        }
        if places.len() > 1 {
            ref_index_position = add_index(&mut out, places, bs, true)?.unwrap_or(0);
        }
    }

    // Log blocks follow at the next byte. A file that starts with them has the position 0.
    let mut log_position: u64 = 0;
    let mut log_index_position: u64 = 0;
    if !logs.is_empty() {
        let file_header = if refs.is_empty() { header_len } else { 0 };
        let records = logs.iter().map(|log| Ok(encode_log(log)));
        let blocks = fill(BLOCK_TYPE_LOG, file_header, bs, records)?;
        let mut places = Vec::with_capacity(blocks.len());
        for (idx, block) in blocks.into_iter().enumerate() {
            let place = if idx == 0 && refs.is_empty() {
                0
            } else {
                out.len() as u64
            };
            places.push((block.last_key().to_vec(), place));
            out.extend_from_slice(&block.finish_deflated()?);
        }
        log_position = places[0].1;
        if places.len() > 1 {
            log_index_position = add_index(&mut out, places, bs, false)?.unwrap_or(0);
        }
    }

    // Build footer (header copy + 5x u64 offsets + CRC32).
    let mut footer = header.encode();
    footer.extend_from_slice(&ref_index_position.to_be_bytes());
    footer.extend_from_slice(&0u64.to_be_bytes()); // obj_position (59b) | obj_id_len (5b)
    footer.extend_from_slice(&0u64.to_be_bytes()); // obj_index_position
    footer.extend_from_slice(&log_position.to_be_bytes());
    footer.extend_from_slice(&log_index_position.to_be_bytes());
    let crc = crc32fast::hash(&footer);
    footer.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&footer);
    Ok(out)
}

/// Verified reader over a single immutable `.ref` table buffer.
#[derive(Debug, Clone)]
pub struct TableReader {
    data: Vec<u8>,
    footer: TableFooter,
}

impl TableReader {
    /// Parse and verify header, footer, and CRC-32 checksum of a `.ref` table.
    pub fn from_bytes(data: Vec<u8>) -> Result<Self, RefsError> {
        let header = TableHeader::decode(&data)?;
        let fsize = header.footer_size();
        if data.len() < header.header_size() + fsize {
            return Err(RefsError::Corrupt(
                "reftable: file smaller than header + footer".into(),
            ));
        }
        let footer_start = data.len() - fsize;
        let fbytes = &data[footer_start..];
        let crc_bytes: [u8; 4] = fbytes
            .get(fsize - 4..)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| RefsError::Corrupt("reftable: truncated footer CRC".into()))?;
        let expected_crc = u32::from_be_bytes(crc_bytes);
        let actual_crc = crc32fast::hash(&fbytes[..fsize - 4]);
        if expected_crc != actual_crc {
            return Err(RefsError::Corrupt(format!(
                "reftable: footer CRC-32 mismatch (expected 0x{expected_crc:08x}, got 0x{actual_crc:08x})"
            )));
        }
        let footer_header = TableHeader::decode(fbytes)?;
        if footer_header != header {
            return Err(RefsError::Corrupt(
                "reftable: header and footer metadata mismatch".into(),
            ));
        }
        let read_footer_u64 = |start: usize| -> Result<u64, RefsError> {
            let arr: [u8; 8] = fbytes
                .get(start..start.saturating_add(8))
                .and_then(|s| s.try_into().ok())
                .ok_or_else(|| RefsError::Corrupt("reftable: truncated footer offset".into()))?;
            Ok(u64::from_be_bytes(arr))
        };
        let off = header.header_size();
        let ref_index_position = read_footer_u64(off)?;
        let obj_pos_and_len = read_footer_u64(off + 8)?;
        let obj_position = obj_pos_and_len >> 5;
        let obj_id_len = (obj_pos_and_len & 0x1f) as u8;
        let obj_index_position = read_footer_u64(off + 16)?;
        let log_position = read_footer_u64(off + 24)?;
        let log_index_position = read_footer_u64(off + 32)?;
        // As git, which finds the damage before it shows a ref.
        let log = usize::try_from(log_position).unwrap_or(usize::MAX);
        if log != 0 && data.get(log) != Some(&b'g') {
            return Err(RefsError::Corrupt(
                "reftable: the log section does not begin with a log block".into(),
            ));
        }

        Ok(Self {
            data,
            footer: TableFooter {
                header,
                ref_index_position,
                obj_position,
                obj_id_len,
                obj_index_position,
                log_position,
                log_index_position,
                crc32: expected_crc,
            },
        })
    }

    pub fn header(&self) -> TableHeader {
        self.footer.header
    }

    pub fn footer(&self) -> TableFooter {
        self.footer
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    fn footer_start(&self) -> usize {
        self.data.len() - self.footer.header.footer_size()
    }

    fn ref_section_end(&self) -> usize {
        let mut end = self.footer_start();
        for &pos in &[
            self.footer.ref_index_position,
            self.footer.obj_position,
            self.footer.log_position,
        ] {
            if pos > 0 && (pos as usize) < end {
                end = pos as usize;
            }
        }
        end
    }

    /// The type of the first block, which follows the header of the file.
    fn first_block_type(&self) -> Option<u8> {
        let start = self.footer.header.header_size();
        let blocks = self.data.get(start..self.footer_start());
        blocks.and_then(|blocks| blocks.first().copied())
    }

    /// Whether a ref block is longer than the header says. git takes the table for corrupt from
    /// there on; releases of arks wrote such blocks for refs with long names.
    pub fn has_oversized_block(&self) -> bool {
        let bs = self.footer.header.block_size as usize;
        let ref_end = self.ref_section_end();
        let mut off = 0usize;
        while bs > 0 && off < ref_end && self.first_block_type() == Some(BLOCK_TYPE_REF) {
            match self.slice_block_at(off) {
                Ok((block, _, end)) if block[0] == BLOCK_TYPE_REF => {
                    if end - off > bs {
                        return true;
                    }
                    off = advance_block_offset(end, bs, ref_end);
                }
                _ => return false,
            }
        }
        false
    }

    fn slice_block_at(&self, offset: usize) -> Result<(&[u8], usize, usize), RefsError> {
        let h_off = if offset == 0 {
            self.footer.header.header_size()
        } else {
            0
        };
        let start = offset + h_off;
        if start + 4 > self.footer_start() {
            return Err(RefsError::Corrupt(
                "reftable: block offset past footer".into(),
            ));
        }
        let (_btype, total_len) = read_block_header(&self.data[start..])?;
        let block_end = offset + total_len;
        if block_end > self.footer_start() || block_end < start + 4 {
            return Err(RefsError::Corrupt("reftable: invalid block length".into()));
        }
        Ok((&self.data[start..block_end], h_off, block_end))
    }

    /// Look up a single ref by exact name using index block + restart binary search.
    pub fn seek_ref(&self, name: &str) -> Result<Option<RefRecord>, RefsError> {
        let ref_end = self.ref_section_end();
        let hlen = self.footer.header.header_size();
        if ref_end <= hlen || self.first_block_type() != Some(BLOCK_TYPE_REF) {
            return Ok(None);
        }

        // If a ref index block exists, binary search it to find the exact `'r'` block offset.
        if self.footer.ref_index_position > 0 {
            // Each level leads to an earlier place in the file, the last one to a ref block.
            let mut off = self.footer.ref_index_position as usize;
            let (rblock, h_off) = loop {
                let (block, h_off, _) = self.slice_block_at(off)?;
                if block[0] == BLOCK_TYPE_REF {
                    break (block, h_off);
                }
                let records = decode_index_block(block)?;
                let at = records.partition_point(|r| r.last_key.as_slice() < name.as_bytes());
                let Some(next) = records.get(at).map(|r| r.offset as usize) else {
                    return Ok(None);
                };
                if next >= off {
                    return Err(RefsError::Corrupt("reftable: an index leads back".into()));
                }
                off = next;
            };
            return seek_ref_in_block(
                rblock,
                h_off,
                self.footer.header.min_update_index,
                self.footer.header.oid_kind,
                name,
            );
        }

        // Otherwise scan the ref block(s) directly (usually 1 block).
        let mut off = 0usize;
        let bs = self.footer.header.block_size as usize;
        while off < ref_end {
            let (rblock, h_off, end) = self.slice_block_at(off)?;
            if rblock[0] != BLOCK_TYPE_REF {
                break;
            }
            if let Some(found) = seek_ref_in_block(
                rblock,
                h_off,
                self.footer.header.min_update_index,
                self.footer.header.oid_kind,
                name,
            )? {
                return Ok(Some(found));
            }
            off = advance_block_offset(end, bs, ref_end);
        }
        Ok(None)
    }

    /// Read all ref records in sorted order from this table.
    pub fn all_refs(&self) -> Result<Vec<RefRecord>, RefsError> {
        let ref_end = self.ref_section_end();
        let hlen = self.footer.header.header_size();
        if ref_end <= hlen || self.first_block_type() != Some(BLOCK_TYPE_REF) {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut off = 0usize;
        let bs = self.footer.header.block_size as usize;
        while off < ref_end {
            let (rblock, h_off, end) = self.slice_block_at(off)?;
            if rblock[0] != BLOCK_TYPE_REF {
                break;
            }
            let recs = decode_ref_block(
                rblock,
                h_off,
                self.footer.header.min_update_index,
                self.footer.header.oid_kind,
            )?;
            out.extend(recs);
            off = advance_block_offset(end, bs, ref_end);
        }
        Ok(out)
    }

    /// Read all log records from this table, in the order of their keys.
    ///
    /// There can be several log blocks without an index: measured, git 2.56.1 writes none for
    /// two or three.
    pub fn all_logs(&self) -> Result<Vec<LogRecord>, RefsError> {
        let header = self.footer.header;
        let mut off = match self.footer.log_position as usize {
            0 if self.first_block_type() == Some(BLOCK_TYPE_LOG) => header.header_size(),
            0 => return Ok(Vec::new()),
            position => position,
        };
        let end = self.footer_start();
        let mut out = Vec::new();
        while off < end && self.data[off] != BLOCK_TYPE_INDEX {
            let file_header = if off == header.header_size() { off } else { 0 };
            let block = &self.data[off..end];
            let (logs, len) = decode_log_block(block, file_header, header.oid_kind)?;
            out.extend(logs);
            off += len;
        }
        // The index can have several levels; the footer names the last block.
        let logs_end = off;
        let mut last = 0;
        while off < end && self.data[off] == BLOCK_TYPE_INDEX {
            last = off;
            off += read_block_header(&self.data[off..])?.1;
            off += self.data[off.min(end)..end]
                .iter()
                .take_while(|b| **b == 0)
                .count();
        }
        // Who asks may delete what no log names, so a part that is not read is an error.
        if logs_end != end && (off != end || last != self.footer.log_index_position as usize) {
            return Err(RefsError::Corrupt(
                "reftable: the log blocks do not end where the footer says".into(),
            ));
        }
        Ok(out)
    }

    /// Strictly verify every block (refs, index, logs) and ordering invariants.
    pub fn verify(&self) -> Result<(), RefsError> {
        let refs = self.all_refs()?;
        if self.has_oversized_block() {
            return Err(RefsError::Corrupt(
                "reftable: a ref block is longer than the block size, so git cannot read it; \
                 `arks pack-refs` writes the table anew"
                    .into(),
            ));
        }
        for w in refs.windows(2) {
            if w[0].refname >= w[1].refname {
                return Err(RefsError::Corrupt(format!(
                    "reftable: ref records out of order ({} >= {})",
                    w[0].refname, w[1].refname
                )));
            }
        }
        if self.footer.ref_index_position > 0 {
            let (iblock, _, _) = self.slice_block_at(self.footer.ref_index_position as usize)?;
            if iblock[0] != BLOCK_TYPE_INDEX {
                return Err(RefsError::Corrupt(
                    "reftable: ref_index_position does not point to an 'i' block".into(),
                ));
            }
            let _ = decode_index_block(iblock)?;
        }
        let _ = self.all_logs()?;
        Ok(())
    }
}

fn advance_block_offset(end: usize, block_size: usize, limit: usize) -> usize {
    if block_size == 0 {
        return end;
    }
    let rem = end % block_size;
    let next = if rem == 0 {
        end
    } else {
        end + (block_size - rem)
    };
    next.min(limit)
}
