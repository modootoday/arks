//! What the comparison of directory states keeps of a directory.

use std::collections::BTreeMap;

/// Deterministic directory state fingerprint resilient to coarse filesystem mtime
/// ticks (e.g., Windows NTFS 15.6 ms timer granularity) and in-place file edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirFingerprint {
    pub(super) dir_mtime_ns: u128,
    pub(super) max_entry_mtime_ns: u128,
    pub(super) child_count: usize,
    pub(super) child_digest: u64,
    pub(super) racy_file_hashes: BTreeMap<String, u64>,
}

impl DirFingerprint {
    /// Returns `true` if metadata changed or if any recently touched small regular file
    /// changed content within the coarse mtime tick window.
    pub(super) fn has_changed_from(&self, prev: &Self) -> bool {
        if self.dir_mtime_ns != prev.dir_mtime_ns
            || self.max_entry_mtime_ns != prev.max_entry_mtime_ns
            || self.child_count != prev.child_count
            || self.child_digest != prev.child_digest
        {
            return true;
        }
        for (name, hash) in &self.racy_file_hashes {
            if let Some(prev_hash) = prev.racy_file_hashes.get(name)
                && prev_hash != hash
            {
                return true;
            }
        }
        false
    }
}

pub(super) struct ChildDigestEntry {
    pub(super) name: String,
    pub(super) kind: u8,
    pub(super) executable: u8,
    pub(super) size: u64,
    pub(super) mtime_ns: u128,
    pub(super) ctime_ns: i128,
    pub(super) ino: u64,
    pub(super) symlink_target_len: u64,
    pub(super) symlink_target_hash: u64,
}
