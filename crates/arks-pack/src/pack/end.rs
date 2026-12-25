//! The end of a pack, found while its bytes arrive.
//!
//! Primary: <https://git-scm.com/docs/gitformat-pack>

use super::entry::{
    OBJ_OFS_DELTA, OBJ_REF_DELTA, read_ofs_offset, read_type_and_size, validate_type,
};
use super::header::{HEADER_LEN, SIGNATURE, parse_header};
use crate::error::PackError;
use arks_hash::ObjectFormat;
use flate2::{Decompress, FlushDecompress, Status};

/// Follows the entries of a pack up to its checksum. The checksum and the objects are not
/// checked: whoever reads the pack does that.
pub struct PackEnd {
    format: ObjectFormat,
    /// Up to here the pack is read.
    at: usize,
    /// The entries that are left, the one that is being read among them; `None` before the
    /// header.
    left: Option<u32>,
    /// The size the entry that is being read has unpacked.
    body: Option<u64>,
    inflate: Decompress,
    unpacked: Vec<u8>,
}

impl PackEnd {
    pub fn new(format: ObjectFormat) -> Self {
        Self {
            format,
            at: 0,
            left: None,
            body: None,
            inflate: Decompress::new(true),
            unpacked: vec![0; 64 * 1024],
        }
    }

    /// The length of the pack at the start of `bytes`, or `None` when more has to arrive.
    /// Each call gets all bytes so far.
    pub fn find(&mut self, bytes: &[u8]) -> Result<Option<usize>, PackError> {
        loop {
            let read = match (self.left, self.body) {
                (None, _) => self.header(bytes),
                (Some(0), _) => {
                    let end = self.at + self.format.digest_len();
                    return Ok((bytes.len() >= end).then_some(end));
                }
                (Some(left), None) => self.entry(&bytes[self.at..], left),
                (Some(left), Some(size)) => self.body(&bytes[self.at..], left, size),
            };
            match read {
                Ok(()) => {}
                Err(PackError::Truncated) => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }

    fn header(&mut self, bytes: &[u8]) -> Result<(), PackError> {
        let start = bytes.len().min(SIGNATURE.len());
        if bytes[..start] != SIGNATURE[..start] {
            return Err(PackError::BadPackMagic);
        }
        self.left = Some(parse_header(bytes)?.1);
        self.at = HEADER_LEN;
        Ok(())
    }

    fn entry(&mut self, bytes: &[u8], left: u32) -> Result<(), PackError> {
        let (kind, size, mut length) = read_type_and_size(bytes)?;
        validate_type(kind)?;
        if kind == OBJ_OFS_DELTA {
            length += read_ofs_offset(&bytes[length..])?.1;
        } else if kind == OBJ_REF_DELTA {
            length += self.format.digest_len();
        }
        if bytes.len() < length {
            return Err(PackError::Truncated);
        }
        self.at += length;
        self.left = Some(left);
        self.body = Some(size);
        self.inflate.reset(true);
        Ok(())
    }

    fn body(&mut self, bytes: &[u8], left: u32, size: u64) -> Result<(), PackError> {
        let (read, written) = (self.inflate.total_in(), self.inflate.total_out());
        let status = self
            .inflate
            .decompress(bytes, &mut self.unpacked, FlushDecompress::None)
            .map_err(|e| PackError::Zlib(e.to_string()))?;
        let (read, now) = (self.inflate.total_in() - read, self.inflate.total_out());
        self.at += read as usize;
        if now > size || (status == Status::StreamEnd && now != size) {
            return Err(PackError::SizeMismatch {
                declared: size,
                actual: now as usize,
            });
        }
        if status == Status::StreamEnd {
            self.left = Some(left - 1);
            self.body = None;
        } else if read == 0 && now == written {
            return Err(PackError::Truncated);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::entry::{write_ofs_offset, write_type_and_size, zlib_compress};
    use super::super::header::write_header;
    use super::*;
    use crate::checksum::append_checksum;

    fn pack(format: ObjectFormat) -> Vec<u8> {
        let mut pack = Vec::new();
        write_header(&mut pack, 4);
        let long: Vec<u8> = (0..200_000u32).flat_map(|n| n.to_le_bytes()).collect();
        for (kind, content) in [(3, &long[..]), (3, b""), (6, b"abc"), (7, b"abcd")] {
            write_type_and_size(&mut pack, kind, content.len() as u64);
            match kind {
                OBJ_OFS_DELTA => write_ofs_offset(&mut pack, 300).unwrap(),
                OBJ_REF_DELTA => pack.extend(vec![7; format.digest_len()]),
                _ => {}
            }
            pack.extend(zlib_compress(content).unwrap());
        }
        append_checksum(&mut pack, format);
        pack
    }

    #[test]
    fn a_pack_ends_after_its_checksum() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let whole = pack(format);
            let mut more = whole.clone();
            more.extend(b"0000");
            assert_eq!(PackEnd::new(format).find(&more).unwrap(), Some(whole.len()));
            for step in [1, 7, 4096] {
                let mut end = PackEnd::new(format);
                let from = if step == 1 { whole.len() - 200 } else { 0 };
                for n in (from..whole.len()).step_by(step) {
                    assert_eq!(end.find(&whole[..n]).unwrap(), None, "{n}");
                }
                assert_eq!(end.find(&more).unwrap(), Some(whole.len()));
            }
        }
    }

    #[test]
    fn what_is_no_pack_is_refused() {
        let find = |bytes: &[u8]| PackEnd::new(ObjectFormat::Sha1).find(bytes);
        assert_eq!(find(b"").unwrap(), None);
        assert_eq!(find(b"PA").unwrap(), None);
        assert!(find(b"0000").is_err());
        let mut damaged = pack(ObjectFormat::Sha1);
        damaged[20..60].fill(0xff);
        assert!(find(&damaged).is_err());
        let mut size = Vec::new();
        write_header(&mut size, 1);
        write_type_and_size(&mut size, 3, 5);
        size.extend(zlib_compress(b"abc").unwrap());
        assert!(find(&size).is_err());
    }
}
