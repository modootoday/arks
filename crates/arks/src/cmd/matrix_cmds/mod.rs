//! High-traffic Missing pin commands (matrix fill toward [[sot:root/cli-git-help-matrix]]).
//!
//! Cite: pin git 2.39.5 man pages; survey [[research:root/20261111034805]].

mod metadata;
mod objects;
mod ops;

pub use metadata::{
    cmd_check_attr, cmd_check_mailmap, cmd_check_ref_format, cmd_cherry, cmd_column,
    cmd_fmt_merge_msg, cmd_show_branch, cmd_stripspace, cmd_var,
};
pub use objects::{
    cmd_mktag, cmd_mktree, cmd_pack_redundant, cmd_prune, cmd_prune_packed, cmd_show_index,
    cmd_unpack_file, cmd_unpack_objects, cmd_verify_pack,
};
pub use ops::{
    cmd_bugreport, cmd_credential_store, cmd_diagnose, cmd_for_each_repo, cmd_get_tar_commit_id,
    cmd_hook, cmd_merge_file, cmd_merge_tree, cmd_shell, cmd_upload_archive,
};
