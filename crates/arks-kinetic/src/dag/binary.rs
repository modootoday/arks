//! Versioned `ARKSDAG2` binary serialization, fail-closed validation,
//! and safe zero-copy `KineticDagView`.

use super::{DagNode, KineticDag, PathBloom, fnv1a_pair};
use crate::error::KineticError;
use crate::format::dag_dir;
use arks_oid::{Oid, OidKind};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;

impl KineticDag {
    /// Binary format magic header (`ARKSDAG2`).
    pub const BINARY_MAGIC: &'static [u8; 8] = b"ARKSDAG2";

    /// Current binary `index.bin` schema version.
    pub const BINARY_FORMAT_VERSION: u32 = 2;

    /// Encode this `KineticDag` into the versioned `ARKSDAG2` binary format with a sorted
    /// binary-search OID lookup table and a trailing 32-byte SHA-256 integrity checksum.
    pub fn to_binary(&self) -> Result<Vec<u8>, KineticError> {
        let node_count_u32 = u32::try_from(self.nodes.len()).map_err(|_| {
            KineticError::InvalidFormat("K-DAG node count exceeds u32 capacity".to_string())
        })?;

        let oid_kind = match self.nodes.first() {
            Some(first) => Oid::from_hex(&first.oid)
                .map_err(|err| {
                    KineticError::InvalidFormat(format!(
                        "K-DAG node 0 has non-OID hex `{}`: {err}",
                        first.oid
                    ))
                })?
                .kind(),
            None => OidKind::Sha1,
        };
        let oid_len = oid_kind.digest_len();
        let oid_len_u8 = u8::try_from(oid_len).map_err(|_| {
            KineticError::InvalidFormat(format!("unsupported K-DAG OID length {oid_len}"))
        })?;

        let mut commit_oids: Vec<Oid> = Vec::with_capacity(self.nodes.len());
        let mut tree_oids: Vec<Option<Oid>> = Vec::with_capacity(self.nodes.len());
        let mut total_parents_usize: usize = 0;

        for (i, node) in self.nodes.iter().enumerate() {
            let oid = Oid::from_hex(&node.oid).map_err(|err| {
                KineticError::InvalidFormat(format!(
                    "K-DAG node {i} has invalid commit OID `{}`: {err}",
                    node.oid
                ))
            })?;
            if oid.kind() != oid_kind {
                return Err(KineticError::InvalidFormat(format!(
                    "K-DAG node {i} OID width mismatch: expected {oid_len} bytes, got {}",
                    oid.kind().digest_len()
                )));
            }
            let tree_oid = if node.tree_oid.is_empty() {
                None
            } else {
                let toid = Oid::from_hex(&node.tree_oid).map_err(|err| {
                    KineticError::InvalidFormat(format!(
                        "K-DAG node {i} has invalid tree OID `{}`: {err}",
                        node.tree_oid
                    ))
                })?;
                if toid.kind() != oid_kind {
                    return Err(KineticError::InvalidFormat(format!(
                        "K-DAG node {i} tree OID width mismatch: expected {oid_len} bytes, got {}",
                        toid.kind().digest_len()
                    )));
                }
                Some(toid)
            };
            for &p_idx in &node.parents {
                if p_idx >= node_count_u32 {
                    return Err(KineticError::InvalidFormat(format!(
                        "K-DAG node {i} references out-of-bounds parent index {p_idx} (len={node_count_u32})"
                    )));
                }
            }
            total_parents_usize = total_parents_usize
                .checked_add(node.parents.len())
                .ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG total parent count overflow".to_string())
                })?;
            commit_oids.push(oid);
            tree_oids.push(tree_oid);
        }

        let total_parents_u32 = u32::try_from(total_parents_usize).map_err(|_| {
            KineticError::InvalidFormat("K-DAG total parent count exceeds u32 capacity".to_string())
        })?;

        let mut sorted_lookup: Vec<(&[u8], u32)> = commit_oids
            .iter()
            .enumerate()
            .map(|(i, oid)| (oid.as_bytes(), i as u32))
            .collect();
        sorted_lookup.sort_unstable_by(|a, b| a.0.cmp(b.0));
        for pair in sorted_lookup.windows(2) {
            if let [a, b] = pair
                && a.0 == b.0
            {
                return Err(KineticError::InvalidFormat(format!(
                    "duplicate commit OID at K-DAG nodes {} and {}",
                    a.1, b.1
                )));
            }
        }

        let mut bloom_pool: Vec<u8> = Vec::new();
        let mut bloom_meta: Vec<(u32, u16)> = Vec::with_capacity(self.nodes.len());
        for node in &self.nodes {
            if node.changed_paths.lo == 0 && node.changed_paths.hi == 0 {
                let off = u32::try_from(bloom_pool.len()).map_err(|_| {
                    KineticError::InvalidFormat("K-DAG bloom pool exceeds u32 capacity".to_string())
                })?;
                bloom_meta.push((off, 0));
            } else {
                let off = u32::try_from(bloom_pool.len()).map_err(|_| {
                    KineticError::InvalidFormat("K-DAG bloom pool exceeds u32 capacity".to_string())
                })?;
                bloom_pool.extend_from_slice(&node.changed_paths.lo.to_le_bytes());
                bloom_pool.extend_from_slice(&node.changed_paths.hi.to_le_bytes());
                bloom_meta.push((off, 16));
            }
        }
        let bloom_pool_len_u32 = u32::try_from(bloom_pool.len()).map_err(|_| {
            KineticError::InvalidFormat("K-DAG bloom pool exceeds u32 capacity".to_string())
        })?;

        let n = self.nodes.len();
        let total_size = BINARY_HEADER_LEN
            .checked_add(n.checked_mul(oid_len).ok_or_else(|| {
                KineticError::InvalidFormat("K-DAG binary size overflow".to_string())
            })?)
            .and_then(|v| v.checked_add(n.checked_mul(oid_len + 4)?))
            .and_then(|v| v.checked_add(n.checked_mul(oid_len)?))
            .and_then(|v| v.checked_add(n.checked_mul(NODE_RECORD_LEN)?))
            .and_then(|v| v.checked_add(total_parents_usize.checked_mul(4)?))
            .and_then(|v| v.checked_add(bloom_pool.len()))
            .and_then(|v| v.checked_add(CHECKSUM_LEN))
            .ok_or_else(|| KineticError::InvalidFormat("K-DAG binary size overflow".to_string()))?;

        let mut buf = Vec::with_capacity(total_size);

        // 1. Header (28 bytes).
        buf.extend_from_slice(Self::BINARY_MAGIC);
        buf.extend_from_slice(&Self::BINARY_FORMAT_VERSION.to_le_bytes());
        buf.push(oid_len_u8);
        buf.extend_from_slice(&[0u8; 3]);
        buf.extend_from_slice(&node_count_u32.to_le_bytes());
        buf.extend_from_slice(&total_parents_u32.to_le_bytes());
        buf.extend_from_slice(&bloom_pool_len_u32.to_le_bytes());

        // 2. Fixed-width Commit OID table.
        for oid in &commit_oids {
            buf.extend_from_slice(oid.as_bytes());
        }

        // 3. Sorted `(oid_bytes, node_idx: u32)` lookup index table.
        for (oid_bytes, idx) in sorted_lookup {
            buf.extend_from_slice(oid_bytes);
            buf.extend_from_slice(&idx.to_le_bytes());
        }

        // 4. Fixed-width Tree OID table.
        let zero_oid = [0u8; 32];
        for opt_tree in &tree_oids {
            match opt_tree {
                Some(toid) => buf.extend_from_slice(toid.as_bytes()),
                None => buf.extend_from_slice(&zero_oid[..oid_len]),
            }
        }

        // 5. Fixed-width Node Records (28 bytes each).
        let mut parent_cursor: u32 = 0;
        for (i, node) in self.nodes.iter().enumerate() {
            let parent_len = u32::try_from(node.parents.len()).map_err(|_| {
                KineticError::InvalidFormat("K-DAG node parent count exceeds u32".to_string())
            })?;
            let mut flags = 0u8;
            if node.has_merge_ancestor {
                flags |= NODE_FLAG_HAS_MERGE_ANCESTOR;
            }
            if tree_oids.get(i).is_some_and(Option::is_some) {
                flags |= NODE_FLAG_HAS_TREE_OID;
            }
            let (bloom_off, bloom_len) = bloom_meta.get(i).copied().unwrap_or((0, 0));

            buf.extend_from_slice(&parent_cursor.to_le_bytes());
            buf.extend_from_slice(&parent_len.to_le_bytes());
            buf.extend_from_slice(&node.generation.to_le_bytes());
            buf.extend_from_slice(&node.entry.to_le_bytes());
            buf.extend_from_slice(&node.exit.to_le_bytes());
            buf.push(flags);
            buf.push(0u8);
            buf.extend_from_slice(&bloom_len.to_le_bytes());
            buf.extend_from_slice(&bloom_off.to_le_bytes());

            parent_cursor = parent_cursor.checked_add(parent_len).ok_or_else(|| {
                KineticError::InvalidFormat("K-DAG parent offset overflow".to_string())
            })?;
        }

        // 6. Flat Parent Index array.
        for node in &self.nodes {
            for &p_idx in &node.parents {
                buf.extend_from_slice(&p_idx.to_le_bytes());
            }
        }

        // 7. Variable-length Path Bloom segment pool.
        buf.extend_from_slice(&bloom_pool);

        // 8. Trailing 32-byte SHA-256 checksum over all preceding bytes.
        let digest = Sha256::digest(&buf);
        buf.extend_from_slice(&digest);

        Ok(buf)
    }

    /// Decode and validate a `KineticDag` from the versioned `ARKSDAG2` binary format,
    /// verifying magic, header bounds, table integrity, and the trailing SHA-256 checksum
    /// fail-closed while preserving persisted Euler intervals for [`Self::verify_integrity`].
    pub fn from_binary(bytes: &[u8]) -> Result<Self, KineticError> {
        let layout = parse_and_validate_binary(bytes)?;
        let mut nodes = Vec::with_capacity(layout.node_count);

        for i in 0..layout.node_count {
            let oid_off = layout.oid_table_off + i * layout.oid_len;
            let oid_slice = bytes
                .get(oid_off..oid_off + layout.oid_len)
                .ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG commit OID slice out of bounds".to_string())
                })?;
            let oid_hex = Oid::from_bytes(layout.oid_kind, oid_slice)?.to_hex();

            let rec = read_raw_node_record(bytes, layout.records_off + i * NODE_RECORD_LEN)
                .ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG node record out of bounds".to_string())
                })?;

            let tree_oid = if (rec.flags & NODE_FLAG_HAS_TREE_OID) != 0 {
                let tree_off = layout.tree_table_off + i * layout.oid_len;
                let tree_slice =
                    bytes
                        .get(tree_off..tree_off + layout.oid_len)
                        .ok_or_else(|| {
                            KineticError::InvalidFormat(
                                "K-DAG tree OID slice out of bounds".to_string(),
                            )
                        })?;
                Oid::from_bytes(layout.oid_kind, tree_slice)?.to_hex()
            } else {
                String::new()
            };

            let mut parents = Vec::with_capacity(rec.parent_len as usize);
            let p_start = rec.parent_off as usize;
            let p_end = p_start + rec.parent_len as usize;
            for p_slot in p_start..p_end {
                let p_idx =
                    read_u32_le(bytes, layout.parents_off + p_slot * 4).ok_or_else(|| {
                        KineticError::InvalidFormat("K-DAG parent index out of bounds".to_string())
                    })?;
                parents.push(p_idx);
            }

            let changed_paths = if rec.bloom_len == 0 {
                PathBloom::default()
            } else {
                let b_off = layout.bloom_pool_off + rec.bloom_off as usize;
                let lo = read_u64_le(bytes, b_off).ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG bloom lo out of bounds".to_string())
                })?;
                let hi = read_u64_le(bytes, b_off + 8).ok_or_else(|| {
                    KineticError::InvalidFormat("K-DAG bloom hi out of bounds".to_string())
                })?;
                PathBloom { lo, hi }
            };

            nodes.push(DagNode {
                oid: oid_hex,
                tree_oid,
                parents,
                generation: rec.generation,
                entry: rec.entry,
                exit: rec.exit,
                has_merge_ancestor: (rec.flags & NODE_FLAG_HAS_MERGE_ANCESTOR) != 0,
                changed_paths,
            });
        }

        let mut dag = Self {
            version: Self::FORMAT_VERSION,
            nodes,
            oid_to_idx: HashMap::new(),
            children_map: Vec::new(),
            fp_prev_merge: Vec::new(),
        };
        dag.rebuild_lookup_tables();
        Ok(dag)
    }
}

pub(super) const BINARY_HEADER_LEN: usize = 28;
pub(super) const NODE_RECORD_LEN: usize = 28;
pub(super) const CHECKSUM_LEN: usize = 32;
const NODE_FLAG_HAS_MERGE_ANCESTOR: u8 = 0x01;
const NODE_FLAG_HAS_TREE_OID: u8 = 0x02;
const KNOWN_NODE_FLAGS_MASK: u8 = NODE_FLAG_HAS_MERGE_ANCESTOR | NODE_FLAG_HAS_TREE_OID;

#[derive(Debug, Clone, Copy)]
struct BinaryDagLayout {
    oid_kind: OidKind,
    oid_len: usize,
    node_count: usize,
    oid_table_off: usize,
    lookup_table_off: usize,
    tree_table_off: usize,
    records_off: usize,
    parents_off: usize,
    bloom_pool_off: usize,
}

#[derive(Debug, Clone, Copy)]
struct RawNodeRecord {
    parent_off: u32,
    parent_len: u32,
    generation: u32,
    entry: u32,
    exit: u32,
    flags: u8,
    pad: u8,
    bloom_len: u16,
    bloom_off: u32,
}

impl RawNodeRecord {
    #[inline]
    fn has_merge_ancestor(&self) -> bool {
        (self.flags & NODE_FLAG_HAS_MERGE_ANCESTOR) != 0
    }
}

#[inline]
fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    let arr: [u8; 2] = slice.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> Option<u64> {
    let slice = bytes.get(off..off.checked_add(8)?)?;
    let arr: [u8; 8] = slice.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

#[inline]
fn read_raw_node_record(bytes: &[u8], off: usize) -> Option<RawNodeRecord> {
    let parent_off = read_u32_le(bytes, off)?;
    let parent_len = read_u32_le(bytes, off + 4)?;
    let generation = read_u32_le(bytes, off + 8)?;
    let entry = read_u32_le(bytes, off + 12)?;
    let exit = read_u32_le(bytes, off + 16)?;
    let flags = *bytes.get(off + 20)?;
    let pad = *bytes.get(off + 21)?;
    let bloom_len = read_u16_le(bytes, off + 22)?;
    let bloom_off = read_u32_le(bytes, off + 24)?;
    Some(RawNodeRecord {
        parent_off,
        parent_len,
        generation,
        entry,
        exit,
        flags,
        pad,
        bloom_len,
        bloom_off,
    })
}

fn parse_and_validate_binary(bytes: &[u8]) -> Result<BinaryDagLayout, KineticError> {
    if bytes.len() < BINARY_HEADER_LEN + CHECKSUM_LEN {
        return Err(KineticError::InvalidFormat(format!(
            "truncated K-DAG binary index: {} bytes (minimum {})",
            bytes.len(),
            BINARY_HEADER_LEN + CHECKSUM_LEN
        )));
    }
    if bytes.get(0..8) != Some(KineticDag::BINARY_MAGIC.as_slice()) {
        return Err(KineticError::InvalidFormat(
            "invalid K-DAG binary magic (expected ARKSDAG2)".to_string(),
        ));
    }

    let payload_len = bytes.len() - CHECKSUM_LEN;
    let payload = bytes.get(..payload_len).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG payload slice out of bounds".to_string())
    })?;
    let stored_checksum = bytes.get(payload_len..).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG checksum slice out of bounds".to_string())
    })?;
    let computed_checksum = Sha256::digest(payload);
    if stored_checksum != computed_checksum.as_slice() {
        return Err(KineticError::InvalidFormat(
            "K-DAG binary index SHA-256 checksum mismatch".to_string(),
        ));
    }

    let version = read_u32_le(bytes, 8).ok_or_else(|| {
        KineticError::InvalidFormat("missing K-DAG binary header version".to_string())
    })?;
    if version != KineticDag::BINARY_FORMAT_VERSION {
        return Err(KineticError::InvalidFormat(format!(
            "unsupported K-DAG binary version {version} (expected {})",
            KineticDag::BINARY_FORMAT_VERSION
        )));
    }

    let oid_len_u8 = *bytes
        .get(12)
        .ok_or_else(|| KineticError::InvalidFormat("missing K-DAG header oid_len".to_string()))?;
    let oid_kind = match oid_len_u8 {
        20 => OidKind::Sha1,
        32 => OidKind::Sha256,
        other => {
            return Err(KineticError::InvalidFormat(format!(
                "unsupported K-DAG OID byte length {other} (expected 20 or 32)"
            )));
        }
    };
    let oid_len = oid_kind.digest_len();

    if bytes.get(13..16) != Some([0u8, 0u8, 0u8].as_slice()) {
        return Err(KineticError::InvalidFormat(
            "non-zero reserved header bytes in K-DAG binary index".to_string(),
        ));
    }

    let node_count_u32 = read_u32_le(bytes, 16)
        .ok_or_else(|| KineticError::InvalidFormat("missing K-DAG node_count".to_string()))?;
    let total_parents_u32 = read_u32_le(bytes, 20)
        .ok_or_else(|| KineticError::InvalidFormat("missing K-DAG total_parents".to_string()))?;
    let bloom_pool_len_u32 = read_u32_le(bytes, 24)
        .ok_or_else(|| KineticError::InvalidFormat("missing K-DAG bloom_pool_len".to_string()))?;

    let node_count = node_count_u32 as usize;
    let total_parents = total_parents_u32 as usize;
    let bloom_pool_len = bloom_pool_len_u32 as usize;

    let oid_table_off = BINARY_HEADER_LEN;
    let oid_table_len = node_count
        .checked_mul(oid_len)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG OID table size overflow".to_string()))?;
    let lookup_table_off = oid_table_off.checked_add(oid_table_len).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG lookup table offset overflow".to_string())
    })?;
    let lookup_stride = oid_len + 4;
    let lookup_table_len = node_count.checked_mul(lookup_stride).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG lookup table size overflow".to_string())
    })?;
    let tree_table_off = lookup_table_off
        .checked_add(lookup_table_len)
        .ok_or_else(|| {
            KineticError::InvalidFormat("K-DAG tree table offset overflow".to_string())
        })?;
    let records_off = tree_table_off
        .checked_add(oid_table_len)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG records offset overflow".to_string()))?;
    let records_len = node_count
        .checked_mul(NODE_RECORD_LEN)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG records size overflow".to_string()))?;
    let parents_off = records_off
        .checked_add(records_len)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG parents offset overflow".to_string()))?;
    let parents_len = total_parents
        .checked_mul(4)
        .ok_or_else(|| KineticError::InvalidFormat("K-DAG parents size overflow".to_string()))?;
    let bloom_pool_off = parents_off.checked_add(parents_len).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG bloom pool offset overflow".to_string())
    })?;
    let expected_payload_len = bloom_pool_off.checked_add(bloom_pool_len).ok_or_else(|| {
        KineticError::InvalidFormat("K-DAG total payload size overflow".to_string())
    })?;

    if expected_payload_len != payload_len {
        return Err(KineticError::InvalidFormat(format!(
            "K-DAG binary length mismatch: expected {} bytes, found {}",
            expected_payload_len.saturating_add(CHECKSUM_LEN),
            bytes.len()
        )));
    }

    // Validate all fixed-width node record bounds and flag bits.
    for i in 0..node_count {
        let rec =
            read_raw_node_record(bytes, records_off + i * NODE_RECORD_LEN).ok_or_else(|| {
                KineticError::InvalidFormat(format!("K-DAG node record {i} out of bounds"))
            })?;
        if (rec.flags & !KNOWN_NODE_FLAGS_MASK) != 0 || rec.pad != 0 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG node record {i} has unknown flags/padding (flags=0x{:02x}, pad=0x{:02x})",
                rec.flags, rec.pad
            )));
        }
        let parent_end = rec.parent_off.checked_add(rec.parent_len).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG node {i} parent slice overflow"))
        })?;
        if parent_end > total_parents_u32 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG node {i} parent slice [{}, {}) exceeds total_parents {total_parents_u32}",
                rec.parent_off, parent_end
            )));
        }
        if rec.bloom_len != 0 && rec.bloom_len < 16 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG node {i} has invalid bloom_len {} (expected 0 or >= 16)",
                rec.bloom_len
            )));
        }
        let bloom_end = rec
            .bloom_off
            .checked_add(u32::from(rec.bloom_len))
            .ok_or_else(|| {
                KineticError::InvalidFormat(format!("K-DAG node {i} bloom slice overflow"))
            })?;
        if bloom_end > bloom_pool_len_u32 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG node {i} bloom slice [{}, {}) exceeds bloom_pool_len {bloom_pool_len_u32}",
                rec.bloom_off, bloom_end
            )));
        }
    }

    // Validate all parent indices reference in-bounds nodes.
    for p_slot in 0..total_parents {
        let p_idx = read_u32_le(bytes, parents_off + p_slot * 4).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG parent slot {p_slot} out of bounds"))
        })?;
        if p_idx >= node_count_u32 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG parent slot {p_slot} references out-of-bounds node {p_idx} (node_count={node_count_u32})"
            )));
        }
    }

    // Validate sorted lookup table: strictly increasing OIDs, valid node_idx, exact OID binding.
    let mut prev_oid: Option<&[u8]> = None;
    for j in 0..node_count {
        let entry_off = lookup_table_off + j * lookup_stride;
        let lookup_oid = bytes.get(entry_off..entry_off + oid_len).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG lookup entry {j} out of bounds"))
        })?;
        let node_idx = read_u32_le(bytes, entry_off + oid_len).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG lookup index {j} out of bounds"))
        })?;
        if node_idx >= node_count_u32 {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG lookup entry {j} references out-of-bounds node_idx {node_idx}"
            )));
        }
        let table_off = oid_table_off + (node_idx as usize) * oid_len;
        let table_oid = bytes.get(table_off..table_off + oid_len).ok_or_else(|| {
            KineticError::InvalidFormat(format!("K-DAG OID table entry {node_idx} out of bounds"))
        })?;
        if lookup_oid != table_oid {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG lookup entry {j} OID does not match OID table entry {node_idx}"
            )));
        }
        if let Some(prev) = prev_oid
            && prev >= lookup_oid
        {
            return Err(KineticError::InvalidFormat(format!(
                "K-DAG lookup table is not strictly sorted at entry {j}"
            )));
        }
        prev_oid = Some(lookup_oid);
    }

    Ok(BinaryDagLayout {
        oid_kind,
        oid_len,
        node_count,
        oid_table_off,
        lookup_table_off,
        tree_table_off,
        records_off,
        parents_off,
        bloom_pool_off,
    })
}

/// Safe bounded-slice zero-copy view over a binary `ARKSDAG2` `K-DAG` index buffer.
///
/// Backed by `Arc<[u8]>` with `#![forbid(unsafe_code)]`: performs `O(log N)` binary-search
/// OID lookup, O(1) generation/Euler-interval ancestry checks, and changed-path Bloom probes
/// directly against the validated binary buffer without constructing per-node heap objects
/// or a `HashMap`.
#[derive(Debug, Clone)]
pub struct KineticDagView {
    data: Arc<[u8]>,
    oid_kind: OidKind,
    oid_len: usize,
    node_count: usize,
    lookup_table_off: usize,
    records_off: usize,
    parents_off: usize,
    bloom_pool_off: usize,
}

impl KineticDagView {
    /// Open and validate `.git/arks/kinetic/dag/index.bin` as a zero-copy view if present.
    pub fn open(common_dir: &Path) -> Result<Option<Self>, KineticError> {
        let path = dag_dir(common_dir).join("index.bin");
        match fs::read(&path) {
            Ok(bytes) => Self::from_bytes(Arc::from(bytes)).map(Some),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Construct a validated zero-copy view over an in-memory `ARKSDAG2` byte buffer,
    /// verifying header bounds, table invariants, and trailing SHA-256 checksum fail-closed.
    pub fn from_bytes(bytes: Arc<[u8]>) -> Result<Self, KineticError> {
        let layout = parse_and_validate_binary(&bytes)?;
        Ok(Self {
            data: bytes,
            oid_kind: layout.oid_kind,
            oid_len: layout.oid_len,
            node_count: layout.node_count,
            lookup_table_off: layout.lookup_table_off,
            records_off: layout.records_off,
            parents_off: layout.parents_off,
            bloom_pool_off: layout.bloom_pool_off,
        })
    }

    /// Total number of indexed commit nodes in this view.
    pub fn node_count(&self) -> usize {
        self.node_count
    }

    /// OID width (`Sha1` or `Sha256`) of this binary index.
    pub fn oid_kind(&self) -> OidKind {
        self.oid_kind
    }

    /// Look up the dense node index for `oid` in `O(log N)` directly against the sorted
    /// binary lookup table without allocating a `HashMap`.
    pub fn lookup_idx(&self, oid: &Oid) -> Option<u32> {
        if oid.kind() != self.oid_kind {
            return None;
        }
        let target = oid.as_bytes();
        if target.len() != self.oid_len {
            return None;
        }
        let stride = self.oid_len + 4;
        let mut lo = 0usize;
        let mut hi = self.node_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry_off = self.lookup_table_off + mid * stride;
            let mid_oid = self.data.get(entry_off..entry_off + self.oid_len)?;
            match mid_oid.cmp(target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    return read_u32_le(&self.data, entry_off + self.oid_len);
                }
            }
        }
        None
    }

    /// Read the topological generation number for node `idx`, or `None` if out of bounds.
    pub fn generation(&self, idx: u32) -> Option<u32> {
        self.raw_record(idx).map(|rec| rec.generation)
    }

    /// Amortized O(1) ancestry test directly on the zero-copy binary buffer: true iff
    /// `ancestor` is equal to or an ancestor of `descendant` in this index.
    pub fn is_ancestor(&self, ancestor: &Oid, descendant: &Oid) -> bool {
        let (Some(a_idx), Some(d_idx)) = (self.lookup_idx(ancestor), self.lookup_idx(descendant))
        else {
            return false;
        };
        if a_idx == d_idx {
            return true;
        }
        let (Some(a_rec), Some(d_rec)) = (self.raw_record(a_idx), self.raw_record(d_idx)) else {
            return false;
        };

        // 1. O(1) generation pruning.
        if a_rec.generation >= d_rec.generation {
            return false;
        }
        // 2. O(1) first-parent spanning-tree Euler interval hit.
        if raw_interval_contains(&a_rec, &d_rec) {
            return true;
        }
        // 3. O(1) merge-free negative pruning.
        if !d_rec.has_merge_ancestor() {
            return false;
        }

        // 4. Generation-pruned traversal through merge-bearing ancestors only.
        let min_gen = a_rec.generation;
        let mut visited: HashSet<u32> = HashSet::new();
        let mut stack: Vec<u32> = vec![d_idx];
        visited.insert(d_idx);

        while let Some(u) = stack.pop() {
            let Some(unode) = self.raw_record(u) else {
                continue;
            };
            if raw_interval_contains(&a_rec, &unode) {
                return true;
            }
            let p_start = unode.parent_off as usize;
            let p_end = p_start.saturating_add(unode.parent_len as usize);
            for p_slot in p_start..p_end {
                let Some(p_idx) = read_u32_le(&self.data, self.parents_off + p_slot * 4) else {
                    continue;
                };
                if p_idx == a_idx {
                    return true;
                }
                let Some(pnode) = self.raw_record(p_idx) else {
                    continue;
                };
                if pnode.generation < min_gen {
                    continue;
                }
                if raw_interval_contains(&a_rec, &pnode) {
                    return true;
                }
                if pnode.has_merge_ancestor() && visited.insert(p_idx) {
                    stack.push(p_idx);
                }
            }
        }
        false
    }

    /// Return `true` if `oid` is indexed and its Changed-Path Bloom filter indicates `path`
    /// may have been modified in this commit (zero false negatives).
    pub fn may_touch_path(&self, oid: &Oid, path: &str) -> bool {
        let Some(idx) = self.lookup_idx(oid) else {
            return false;
        };
        let Some(rec) = self.raw_record(idx) else {
            return false;
        };
        if rec.bloom_len == 0 {
            return false;
        }
        let b_start = self.bloom_pool_off.saturating_add(rec.bloom_off as usize);
        let b_len = usize::from(rec.bloom_len);
        let Some(bloom_slice) = self.data.get(b_start..b_start.saturating_add(b_len)) else {
            return false;
        };
        if bloom_slice.len() == 16 {
            let (Some(lo), Some(hi)) = (read_u64_le(bloom_slice, 0), read_u64_le(bloom_slice, 8))
            else {
                return false;
            };
            return PathBloom { lo, hi }.may_contain(path);
        }
        if bloom_slice.iter().all(|&b| b == 0) {
            return false;
        }
        let n_bits = (bloom_slice.len() as u64).saturating_mul(8);
        if n_bits == 0 {
            return false;
        }
        let (h1, h2) = fnv1a_pair(path.as_bytes());
        for k in 0..4u64 {
            let bit = h1.wrapping_add(k.wrapping_mul(h2)) % n_bits;
            let byte_idx = (bit / 8) as usize;
            let mask = 1u8 << (bit % 8);
            if bloom_slice.get(byte_idx).copied().unwrap_or(0) & mask == 0 {
                return false;
            }
        }
        true
    }

    #[inline]
    fn raw_record(&self, idx: u32) -> Option<RawNodeRecord> {
        let idx_usize = idx as usize;
        if idx_usize >= self.node_count {
            return None;
        }
        read_raw_node_record(&self.data, self.records_off + idx_usize * NODE_RECORD_LEN)
    }
}

#[inline]
fn raw_interval_contains(outer: &RawNodeRecord, inner: &RawNodeRecord) -> bool {
    outer.entry > 0
        && inner.entry > 0
        && outer.entry <= outer.exit
        && inner.entry <= inner.exit
        && outer.entry <= inner.entry
        && inner.exit <= outer.exit
}
