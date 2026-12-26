//! Git index file read/write (M3 Phase R).
//!
//! Primary: <https://git-scm.com/docs/gitformat-index>
//! Cite: `.spec/plan/20261108090648-m3-refs-index-repo.plan.md`
//! No `gix`. No product lease API (L1+).

#![forbid(unsafe_code)]

mod cache_tree;
mod checksum;
mod entry;
mod error;
mod extension;
mod form;
mod header;
mod index;
mod lock;
mod marks;
mod record;
mod saved;
mod seen;
mod sparse;
mod write_back;
mod young;

pub use cache_tree::{CacheTree, TREE_SIGNATURE};
pub use checksum::{Checksum, has_wrong_checksum};
pub use entry::{
    CE_EXTENDED, CE_INTENT_TO_ADD, CE_SKIP_WORKTREE, CE_STAGEMASK, CE_VALID, IndexEntry,
    MODE_SPARSE_DIR, cmp_entries, entries_sorted, wrong_order,
};
pub use error::IndexError;
pub use extension::{IndexExtension, SDIR_SIGNATURE};
pub use form::IndexForm;
pub use index::{Index, sort_entries};
pub use lock::{
    IndexLockGuard, before_index_lock, hold_index_lock, hold_index_lock_as_read, index_lock_path,
    index_locked_by_another, keep_index_lock, keep_index_lock_after_reading, remove_index_locks,
    remove_with_index_locks, update_index_locked, write_index_locked,
};
pub use marks::has_cut_entries;
pub use record::{RecordFields, file_times};
pub use saved::SavedIndex;
pub use seen::{forget_seen_indexes, index_metadata};
pub use write_back::IndexStamp;

#[cfg(test)]
mod tests;
