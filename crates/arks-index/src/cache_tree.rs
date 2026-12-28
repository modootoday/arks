//! Git index `TREE` (cache-tree) extension encode/decode (`gitformat-index`).
//!
//! Primary: <https://git-scm.com/docs/gitformat-index> (§Cache tree).
//!
//! Each recursive node encodes:
//! - NUL-terminated path component (`""` for root; directory basename for children)
//! - ASCII decimal `entry_count` (`-1` when invalidated) + SP
//! - ASCII decimal `subtree_count` + LF
//! - Raw tree OID (`20` bytes SHA-1 / `32` bytes SHA-256) iff `entry_count >= 0`
//! - `subtree_count` child nodes sorted by `name.as_bytes()`.

use crate::error::IndexError;
use crate::extension::IndexExtension;
use arks_oid::{Oid, OidKind};

/// Extension signature for the cache tree.
pub const TREE_SIGNATURE: [u8; 4] = *b"TREE";

/// Directories inside of each other. A deeper cache tree is left out, which only costs time.
const MAX_DEPTH: usize = 256;

/// One node in the Git index `TREE` cache-tree extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheTree {
    /// Directory basename (`""` for the repository root).
    pub name: String,
    /// Number of stage-0 index entries covered by this tree (`-1` when invalid).
    pub entry_count: i64,
    /// Validated Git tree OID (`Some` iff `entry_count >= 0`).
    pub oid: Option<Oid>,
    /// Immediate child directory subtrees sorted by `name.as_bytes()`.
    pub subtrees: Vec<CacheTree>,
}

impl CacheTree {
    /// Returns true when this node carries a valid non-negative entry count and OID.
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.entry_count >= 0 && self.oid.is_some()
    }

    /// Encode this cache-tree into the raw payload of a `TREE` index extension.
    pub fn encode(&self, hash_kind: OidKind) -> Result<Vec<u8>, IndexError> {
        let mut buf = Vec::with_capacity(64);
        self.encode_into(&mut buf, hash_kind)?;
        Ok(buf)
    }

    /// Wrap this cache-tree as an [`IndexExtension`] with signature `b"TREE"`.
    pub fn to_extension(&self, hash_kind: OidKind) -> Result<IndexExtension, IndexError> {
        Ok(IndexExtension {
            signature: TREE_SIGNATURE,
            data: self.encode(hash_kind)?,
        })
    }

    fn encode_into(&self, buf: &mut Vec<u8>, hash_kind: OidKind) -> Result<(), IndexError> {
        use std::fmt::Write as _;
        if self.name.as_bytes().contains(&0) {
            return Err(IndexError::PathNul);
        }
        buf.extend_from_slice(self.name.as_bytes());
        buf.push(0);
        let mut header = String::with_capacity(24);
        let (count, oid_opt) = if self.entry_count >= 0 {
            match self.oid {
                Some(oid) if oid.kind() == hash_kind => (self.entry_count, Some(oid)),
                Some(_) => {
                    return Err(IndexError::Corrupt(
                        "cache-tree OID format does not match index hash".into(),
                    ));
                }
                None => (-1, None),
            }
        } else {
            (-1, None)
        };
        let _ = writeln!(header, "{count} {}", self.subtrees.len());
        buf.extend_from_slice(header.as_bytes());
        if let Some(oid) = oid_opt {
            buf.extend_from_slice(oid.as_bytes());
        }
        // gitformat-index requires child subtrees sorted by raw byte name order.
        let mut order: Vec<usize> = (0..self.subtrees.len()).collect();
        order.sort_by(|&a, &b| {
            self.subtrees[a]
                .name
                .as_bytes()
                .cmp(self.subtrees[b].name.as_bytes())
        });
        for i in order {
            self.subtrees[i].encode_into(buf, hash_kind)?;
        }
        Ok(())
    }

    /// Decode a `TREE` extension payload into a [`CacheTree`].
    pub fn decode(data: &[u8], hash_kind: OidKind) -> Result<Self, IndexError> {
        let mut pos = 0usize;
        let tree = Self::decode_node(data, &mut pos, hash_kind, 0)?;
        if pos != data.len() {
            return Err(IndexError::Corrupt(
                "trailing bytes in TREE cache-tree extension".into(),
            ));
        }
        Ok(tree)
    }

    fn decode_node(
        data: &[u8],
        pos: &mut usize,
        hash_kind: OidKind,
        depth: usize,
    ) -> Result<Self, IndexError> {
        if depth > MAX_DEPTH {
            return Err(IndexError::Corrupt("cache-tree is too deep".into()));
        }
        let nul = data[*pos..]
            .iter()
            .position(|&b| b == 0)
            .ok_or(IndexError::Truncated)?;
        let name = std::str::from_utf8(&data[*pos..*pos + nul])
            .map_err(|_| IndexError::Corrupt("cache-tree name not utf-8".into()))?
            .to_owned();
        *pos += nul + 1;

        let sp = data[*pos..]
            .iter()
            .position(|&b| b == b' ')
            .ok_or(IndexError::Truncated)?;
        let entry_count: i64 = std::str::from_utf8(&data[*pos..*pos + sp])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| IndexError::Corrupt("invalid cache-tree entry count".into()))?;
        *pos += sp + 1;

        let lf = data[*pos..]
            .iter()
            .position(|&b| b == b'\n')
            .ok_or(IndexError::Truncated)?;
        let subtree_count: usize = std::str::from_utf8(&data[*pos..*pos + lf])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| IndexError::Corrupt("invalid cache-tree subtree count".into()))?;
        *pos += lf + 1;

        let oid = if entry_count >= 0 {
            let need = hash_kind.digest_len();
            if *pos + need > data.len() {
                return Err(IndexError::Truncated);
            }
            let oid = Oid::from_bytes(hash_kind, &data[*pos..*pos + need])
                .map_err(|e| IndexError::Corrupt(format!("cache-tree oid: {e}")))?;
            *pos += need;
            Some(oid)
        } else {
            None
        };

        let mut subtrees = Vec::with_capacity(subtree_count.min(1024));
        for _ in 0..subtree_count {
            subtrees.push(Self::decode_node(data, pos, hash_kind, depth + 1)?);
        }

        Ok(Self {
            name,
            entry_count,
            oid,
            subtrees,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid1(b: u8) -> Oid {
        Oid::from_bytes(OidKind::Sha1, &[b; 20]).unwrap()
    }

    fn oid256(b: u8) -> Oid {
        Oid::from_bytes(OidKind::Sha256, &[b; 32]).unwrap()
    }

    #[test]
    fn roundtrip_nested_and_invalidated_subtrees() {
        let ct = CacheTree {
            name: String::new(),
            entry_count: 5,
            oid: Some(oid1(0xaa)),
            subtrees: vec![
                CacheTree {
                    name: "src".into(),
                    entry_count: 3,
                    oid: Some(oid1(0xbb)),
                    subtrees: vec![CacheTree {
                        name: "nested".into(),
                        entry_count: -1,
                        oid: None,
                        subtrees: Vec::new(),
                    }],
                },
                CacheTree {
                    name: "docs".into(),
                    entry_count: 2,
                    oid: Some(oid1(0xcc)),
                    subtrees: Vec::new(),
                },
            ],
        };
        let bytes = ct.encode(OidKind::Sha1).unwrap();
        let decoded = CacheTree::decode(&bytes, OidKind::Sha1).unwrap();
        assert_eq!(decoded.name, "");
        assert_eq!(decoded.entry_count, 5);
        assert_eq!(decoded.oid, Some(oid1(0xaa)));
        // Children are canonically sorted ("docs" before "src").
        assert_eq!(decoded.subtrees[0].name, "docs");
        assert_eq!(decoded.subtrees[1].name, "src");
        assert_eq!(decoded.subtrees[1].subtrees[0].name, "nested");
        assert_eq!(decoded.subtrees[1].subtrees[0].entry_count, -1);
        assert_eq!(decoded.subtrees[1].subtrees[0].oid, None);
    }

    #[test]
    fn roundtrip_sha256_cache_tree() {
        let ct = CacheTree {
            name: String::new(),
            entry_count: 1,
            oid: Some(oid256(0x11)),
            subtrees: Vec::new(),
        };
        let bytes = ct.encode(OidKind::Sha256).unwrap();
        let decoded = CacheTree::decode(&bytes, OidKind::Sha256).unwrap();
        assert_eq!(decoded, ct);
    }

    #[test]
    fn refuses_truncated_payload() {
        let ct = CacheTree {
            name: String::new(),
            entry_count: 1,
            oid: Some(oid1(0x55)),
            subtrees: Vec::new(),
        };
        let bytes = ct.encode(OidKind::Sha1).unwrap();
        assert!(CacheTree::decode(&bytes[..bytes.len() - 1], OidKind::Sha1).is_err());
    }
}
