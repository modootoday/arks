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

/// The signature of an extension and what is in it.
type Extension<'a> = ([u8; 4], &'a [u8]);

/// The next extension, and `offset` behind it. As in git, what is left when an extension does not
/// fit into the file, or fewer bytes than a header has, is no extension and no error. One that a
/// reader has to know, with a small first letter, is refused.
fn next_extension<'a>(
    data: &'a [u8],
    offset: &mut usize,
    checksum_len: usize,
) -> Result<Option<Extension<'a>>, IndexError> {
    let end = data.len().saturating_sub(checksum_len);
    let rest = data.get(*offset..end).unwrap_or_default();
    let Some((head, rest)) = rest.split_at_checked(8) else {
        return Ok(None);
    };
    let sig = [head[0], head[1], head[2], head[3]];
    let size = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
    let refused = |kind| {
        let name = String::from_utf8_lossy(&sig);
        Err(IndexError::RefusedExtension(format!(
            "{name}, a {kind} index"
        )))
    };
    if &sig == LINK || &sig == b"link" {
        return refused("split");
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
    let Some(payload) = rest.get(..size) else {
        return Ok(None);
    };
    *offset += 8 + size;
    Ok(Some((sig, payload)))
}

pub(crate) fn read_extensions(
    data: &[u8],
    mut offset: usize,
    checksum_len: usize,
) -> Result<Vec<IndexExtension>, IndexError> {
    let mut out = Vec::new();
    while let Some((signature, payload)) = next_extension(data, &mut offset, checksum_len)? {
        out.push(IndexExtension {
            signature,
            data: payload.to_vec(),
        });
    }
    Ok(out)
}

/// Look at the extensions without a copy of what is in them. Whether `sdir` is among them: the
/// fast path scanners leave a sparse index to [`crate::Index::read`].
pub(crate) fn validate_extensions(
    data: &[u8],
    mut offset: usize,
    checksum_len: usize,
) -> Result<bool, IndexError> {
    let mut has_sdir = false;
    while let Some((sig, _)) = next_extension(data, &mut offset, checksum_len)? {
        has_sdir |= sig == SDIR_SIGNATURE;
    }
    Ok(has_sdir)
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
