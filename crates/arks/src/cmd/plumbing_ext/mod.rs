//! Helpers for the plumbing family: ref transactions (`update-ref`) and
//! object well-formedness checks (`hash-object -t`).
//!
//! Cite: <https://git-scm.com/docs/git-update-ref>,
//! <https://git-scm.com/docs/git-hash-object>.

mod diag_merge;
pub(crate) mod moment;
mod objects_pack;
pub(crate) mod old_packs;
mod packs;
mod promised;
mod refs_tx;
mod roots;
mod text_format;
mod unreadable;

pub(crate) use diag_merge::{
    MergeFavor, MergeStyle, ReportOpts, ScratchDir, merge_three, unique_merge_file_name,
    write_diagnostics,
};
pub(crate) use objects_pack::{
    loose_fanout_dirs, loose_objects, reachable_all, reachable_with_name_hashes, verify_one_pack,
};
pub(crate) use packs::{Packs, flush_setting, is_to_stay, refuse_damaged_index};
pub(crate) use refs_tx::{RefCheck, RefOp, RefUpdateOpts, update_ref_stdin, validate_object};
pub(crate) use roots::{check_index_checksums, logged};
pub(crate) use text_format::{
    ColumnLayout, ColumnOpts, Mailmap, credential_store, expand_home, fmt_merge_msg, render_columns,
};
