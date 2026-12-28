//! The mode that the index holds for a path, also while its sides are in conflict.

use arks_index::IndexEntry;

/// The mode that `entries`, which are sorted, hold for `path`. In a conflict it is that of our
/// side, and without one the first that is there.
pub(crate) fn mode_before(entries: &[IndexEntry], path: &str) -> Option<u32> {
    let start = entries.partition_point(|e| e.path.as_str() < path);
    let sides = || entries[start..].iter().take_while(|e| e.path == path);
    let ours = sides().find(|e| matches!(e.stage(), 0 | 2));
    ours.or_else(|| sides().next()).map(|e| e.mode)
}
