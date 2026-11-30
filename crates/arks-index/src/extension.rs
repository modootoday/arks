//! Optional index extensions (`gitformat-index`).

use crate::error::IndexError;

/// Raw extension payload preserved for round-trip of known-safe optional blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexExtension {
    pub signature: [u8; 4],
    pub data: Vec<u8>,
}

const LINK: &[u8; 4] = b"LINK";
const SDIR: &[u8; 4] = b"SDIR";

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
        let mut sig = [0u8; 4];
        sig.copy_from_slice(&data[offset..offset + 4]);
        offset += 4;
        let size_bytes: [u8; 4] = data[offset..offset + 4]
            .try_into()
            .map_err(|_| IndexError::Truncated)?;
        let size = u32::from_be_bytes(size_bytes) as usize;
        offset += 4;
        if offset + size > end {
            return Err(IndexError::Truncated);
        }
        if &sig == LINK {
            return Err(IndexError::RefusedExtension("LINK split-index".into()));
        }
        if &sig == SDIR {
            return Err(IndexError::RefusedExtension("SDIR sparse directory".into()));
        }
        if !sig[0].is_ascii_uppercase() {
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
pub(crate) fn validate_extensions(
    data: &[u8],
    mut offset: usize,
    checksum_len: usize,
) -> Result<usize, IndexError> {
    let end = data.len().saturating_sub(checksum_len);
    while offset < end {
        if offset + 8 > end {
            return Err(IndexError::Truncated);
        }
        let mut sig = [0u8; 4];
        sig.copy_from_slice(&data[offset..offset + 4]);
        offset += 4;
        let size_bytes: [u8; 4] = data[offset..offset + 4]
            .try_into()
            .map_err(|_| IndexError::Truncated)?;
        let size = u32::from_be_bytes(size_bytes) as usize;
        offset += 4;
        if offset + size > end {
            return Err(IndexError::Truncated);
        }
        if &sig == LINK {
            return Err(IndexError::RefusedExtension("LINK split-index".into()));
        }
        if &sig == SDIR {
            return Err(IndexError::RefusedExtension("SDIR sparse directory".into()));
        }
        if !sig[0].is_ascii_uppercase() {
            return Err(IndexError::Corrupt(format!(
                "invalid extension signature {:?}",
                std::str::from_utf8(&sig)
            )));
        }
        offset += size;
    }
    Ok(offset)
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
/// Cite: `.spec/sot/arks-index.sot.md` rule 4.
pub fn is_passthrough_safe(signature: &[u8; 4]) -> bool {
    signature != LINK && signature != SDIR && !ENTRY_DEPENDENT.contains(&signature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_dependent_extensions_are_dropped() {
        for sig in [b"TREE", b"UNTR", b"FSMN", b"EOIE", b"IEOT"] {
            assert!(!is_passthrough_safe(sig));
        }
        assert!(is_passthrough_safe(b"REUC"));
    }
}
