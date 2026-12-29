//! Trailing index checksum.

use crate::header::HEADER_LEN;
use arks_hash::{ObjectFormat, hash_container_bytes};
use arks_oid::OidKind;

pub(crate) fn object_format(kind: OidKind) -> ObjectFormat {
    match kind {
        OidKind::Sha1 => ObjectFormat::Sha1,
        OidKind::Sha256 => ObjectFormat::Sha256,
    }
}

pub(crate) fn checksum_len(kind: OidKind) -> usize {
    kind.digest_len()
}

/// Whether an index ends with a checksum that is not the one of its content.
/// Zeros stand for "none was computed" (`index.skipHash`) and are not wrong,
/// nor is a file that is too short to be an index.
///
/// Only a check of the repository asks for this. Every other command reads
/// the index whatever its checksum is.
pub fn has_wrong_checksum(index: &[u8], hash_kind: OidKind) -> bool {
    let Some((content, checksum)) = index
        .len()
        .checked_sub(checksum_len(hash_kind))
        .filter(|end| *end >= HEADER_LEN)
        .map(|end| index.split_at(end))
    else {
        return false;
    };
    checksum.iter().any(|b| *b != 0)
        && hash_container_bytes(object_format(hash_kind), content).as_bytes() != checksum
}

/// The checksum at the end of an index that is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checksum {
    OfTheContent,
    /// Zeros: none is computed. A command that asks for the checksum of an index takes them for
    /// that, see [`has_wrong_checksum`].
    /// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-indexskipHash>
    LeftOut,
}

impl Checksum {
    pub fn left_out_if(is_left_out: bool) -> Self {
        if is_left_out {
            Self::LeftOut
        } else {
            Self::OfTheContent
        }
    }
}

pub(crate) fn append_checksum(buf: &mut Vec<u8>, hash_kind: OidKind, checksum: Checksum) {
    if checksum == Checksum::LeftOut {
        buf.resize(buf.len() + checksum_len(hash_kind), 0);
        return;
    }
    let digest = hash_container_bytes(object_format(hash_kind), buf);
    buf.extend_from_slice(digest.as_bytes());
}
