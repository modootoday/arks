//! The form of an index file that is written: its version and its checksum.

use crate::checksum::Checksum;
use crate::header::{HEADER_LEN, parse_header, validate_version};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Version 3 is not asked for: entries with extended flags need it, and others get version 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexForm {
    pub version: u32,
    pub checksum: Checksum,
}

impl Default for IndexForm {
    fn default() -> Self {
        Self {
            version: 2,
            checksum: Checksum::OfTheContent,
        }
    }
}

impl IndexForm {
    /// The version of the index file at `path` stays. `new_version` is asked where there is no
    /// index file, or none with a sound header.
    pub fn at(path: &Path, checksum: Checksum, new_version: impl FnOnce() -> u32) -> Self {
        Self {
            version: version_at(path).unwrap_or_else(new_version),
            checksum,
        }
    }
}

fn version_at(path: &Path) -> Option<u32> {
    let mut header = [0; HEADER_LEN];
    File::open(path).ok()?.read_exact(&mut header).ok()?;
    let (version, ..) = parse_header(&header).ok()?;
    validate_version(version).is_ok().then_some(version)
}
