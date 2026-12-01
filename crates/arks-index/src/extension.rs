//! Optional index extensions (`gitformat-index`).

use crate::error::IndexError;

/// Raw extension payload preserved for round-trip of known-safe optional blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexExtension {
    pub signature: [u8; 4],
    pub data: Vec<u8>,
}

const LINK: &[u8; 4] = b"LINK";
/// Mandatory extension signature for the sparse-directory index marker (`gitformat-index`).
///
/// Per `gitformat-index(5)`, mandatory extensions begin with a lowercase ASCII byte
/// (`sdir`, `0x73646972`) so readers that do not understand sparse directories fail closed.
pub const SDIR_SIGNATURE: [u8; 4] = *b"sdir";

pub(crate) fn read_extensions(
    data: &[u8],
    mut offset: usize,
    checksum_len: usize,
) -> Result<(Vec<IndexExtension>, usize), IndexError> {
    let end = data.len().saturating_sub(checksum_len);
    let mut out = Vec::new();
    while offset < end {
        if offset + 8 > end {
            return Err(IndexError::Truncated);
        }
        let sig = [
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ];
        offset += 4;
        let size = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        offset += 4;
        if size > end - offset {
            return Err(IndexError::Truncated);
        }
        if &sig == LINK {
            return Err(IndexError::RefusedExtension("LINK split-index".into()));
        }
        if sig == SDIR_SIGNATURE {
            if size != 0 {
                return Err(IndexError::Corrupt(format!(
                    "SDIR sparse-directory extension must have zero payload bytes, got {size}"
                )));
            }
        } else if !sig[0].is_ascii_uppercase() {
            return Err(IndexError::Corrupt(format!(
                "invalid extension signature {:?}",
                std::str::from_utf8(&sig)
            )));
        }
        let payload = data[offset..offset + size].to_vec();
        offset += size;
        out.push(IndexExtension {
            signature: sig,
            data: payload,
        });
    }
    Ok((out, offset))
}

/// Validate extension headers and bounds without cloning extension payloads.
///
/// Returns `(end_offset, has_sdir)` so fast path scanners can detect the `sdir`
/// sparse-index marker and fall back to full [`crate::Index::read`].
pub(crate) fn validate_extensions(
    data: &[u8],
    mut offset: usize,
    checksum_len: usize,
) -> Result<(usize, bool), IndexError> {
    let end = data.len().saturating_sub(checksum_len);
    let mut has_sdir = false;
    while offset < end {
        if offset + 8 > end {
            return Err(IndexError::Truncated);
        }
        let sig = [
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ];
        offset += 4;
        let size = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        offset += 4;
        if size > end - offset {
            return Err(IndexError::Truncated);
        }
        if &sig == LINK {
            return Err(IndexError::RefusedExtension("LINK split-index".into()));
        }
        if sig == SDIR_SIGNATURE {
            if size != 0 {
                return Err(IndexError::Corrupt(format!(
                    "SDIR sparse-directory extension must have zero payload bytes, got {size}"
                )));
            }
            has_sdir = true;
        } else if !sig[0].is_ascii_uppercase() {
            return Err(IndexError::Corrupt(format!(
                "invalid extension signature {:?}",
                std::str::from_utf8(&sig)
            )));
        }
        offset += size;
    }
    Ok((offset, has_sdir))
}

pub(crate) fn write_extensions(buf: &mut Vec<u8>, extensions: &[IndexExtension]) {
    for ext in extensions {
        buf.extend_from_slice(&ext.signature);
        buf.extend_from_slice(&(ext.data.len() as u32).to_be_bytes());
        buf.extend_from_slice(&ext.data);
    }
}

/// Extensions whose payload describes entries, directories or byte offsets
/// (gitformat-index): cache tree, untracked cache, fsmonitor, end-of-index,
/// index-entry offset table. Stale copies make stock Git misread the index.
const ENTRY_DEPENDENT: [&[u8; 4]; 5] = [b"TREE", b"UNTR", b"FSMN", b"EOIE", b"IEOT"];

/// Extensions safe to preserve on rewrite (optional, non-split, entry-independent).
/// `sdir` is managed explicitly by `Index::write_with_cache_tree` rather than blind passthrough.
/// Cite: `.spec/sot/arks-index.sot.md` rule 4.
pub fn is_passthrough_safe(signature: &[u8; 4]) -> bool {
    signature != LINK && signature != &SDIR_SIGNATURE && !ENTRY_DEPENDENT.contains(&signature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_dependent_extensions_are_dropped() {
        for sig in [
            b"TREE", b"UNTR", b"FSMN", b"EOIE", b"IEOT", b"LINK", b"sdir",
        ] {
            assert!(!is_passthrough_safe(sig));
        }
        assert!(is_passthrough_safe(b"REUC"));
    }
}
