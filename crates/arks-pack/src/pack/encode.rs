//! Undeltified pack version 2 encoder and matching idx version 2.
//!
//! Primary: <https://git-scm.com/docs/gitformat-pack>
//! Packed bytes are the raw object payload (no `type SP size NUL` prefix).
//! The object id is still the hash of that loose header plus the payload.

use super::entry::{self, type_of_kind};
use super::header;
use crate::checksum;
use crate::error::PackError;
use crate::idx::{PackIndex, PackIndexEntry};
use crate::writer::{PackCompressor, StreamedPack, StreamingPackWriter};
use arks_hash::ObjectFormat;
use arks_object::RawObject;

/// Undeltified pack version 2 bytes and the matching idx version 2 bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedPack {
    pub pack: Vec<u8>,
    pub idx: Vec<u8>,
}

impl EncodedPack {
    pub fn from_undeltified(
        format: ObjectFormat,
        objects: &[RawObject],
    ) -> Result<Self, PackError> {
        let (pack, entries) = encode_undeltified(format, objects)?;
        let hash_len = format.digest_len();
        let pack_checksum = pack[pack.len() - hash_len..].to_vec();
        let index = PackIndex::from_entries(format, entries, pack_checksum)?;
        let idx = index.encode()?;
        Ok(Self { pack, idx })
    }

    /// Stream an undeltified pack version 2 directly to `writer` without
    /// accumulating the full pack in memory.
    pub fn write_undeltified_streaming<W: std::io::Write>(
        format: ObjectFormat,
        objects: &[RawObject],
        writer: W,
    ) -> Result<StreamedPack<W>, PackError> {
        let count = u32::try_from(objects.len()).map_err(|_| PackError::CountOverflow)?;
        let mut sw = StreamingPackWriter::new(writer, format, count, Some(1))?;
        for object in objects {
            let oid = object.oid(format)?;
            if sw.offset_of(&oid).is_some() {
                return Err(PackError::DuplicateOid);
            }
            sw.add_full(oid, object.kind, &object.payload)?;
        }
        sw.finish()
    }
}

fn encode_undeltified(
    format: ObjectFormat,
    objects: &[RawObject],
) -> Result<(Vec<u8>, Vec<PackIndexEntry>), PackError> {
    let count = u32::try_from(objects.len()).map_err(|_| PackError::CountOverflow)?;
    let mut buf = Vec::new();
    header::write_header(&mut buf, count);
    let mut entries = Vec::with_capacity(objects.len());
    let mut comp = PackCompressor::new(Some(1));
    let mut compressed = Vec::new();
    for object in objects {
        let oid = object.oid(format)?;
        let offset = buf.len() as u64;
        let start = buf.len();
        entry::write_type_and_size(
            &mut buf,
            type_of_kind(object.kind),
            object.payload.len() as u64,
        );
        // gitformat-pack: undeltified compressed data is the raw payload.
        comp.compress_into(&object.payload, &mut compressed)?;
        buf.extend_from_slice(&compressed);
        let crc32 = crc32fast::hash(&buf[start..]);
        entries.push(PackIndexEntry { oid, crc32, offset });
    }
    checksum::append_checksum(&mut buf, format);
    Ok((buf, entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::DecodedPack;
    use arks_object::ObjectKind;

    #[test]
    fn write_undeltified_streaming_matches_in_memory_encoder() {
        let objects = [
            RawObject::new(ObjectKind::Blob, b""),
            RawObject::new(ObjectKind::Blob, b"hello streaming"),
            RawObject::new(ObjectKind::Tree, b"tree-body"),
            RawObject::new(ObjectKind::Commit, b"commit-body"),
            RawObject::new(ObjectKind::Tag, b"tag-body"),
        ];
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let encoded = EncodedPack::from_undeltified(format, &objects).unwrap();
            let streamed =
                EncodedPack::write_undeltified_streaming(format, &objects, Vec::new()).unwrap();
            assert_eq!(streamed.writer, encoded.pack);
            assert_eq!(streamed.bytes_written, encoded.pack.len() as u64);
            assert_eq!(streamed.entries.len(), objects.len());

            let decoded = DecodedPack::decode(&streamed.writer, format).unwrap();
            assert_eq!(decoded.objects.len(), objects.len());
            assert_eq!(decoded.checksum, streamed.checksum);
        }

        let dup = [
            RawObject::new(ObjectKind::Blob, b"dup"),
            RawObject::new(ObjectKind::Blob, b"dup"),
        ];
        let err = EncodedPack::write_undeltified_streaming(ObjectFormat::Sha1, &dup, Vec::new())
            .err()
            .unwrap();
        assert_eq!(err, PackError::DuplicateOid);
    }
}
