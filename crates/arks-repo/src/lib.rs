//! Repository discovery/layout; composes store + refs (M3 Phase R + residual worktree).
//!
//! # Claimed subset (honest)
//!
//! - Discover a Git directory from a start path by walking parents for a `.git`
//!   directory or `.git` file (`gitdir: …`), or treating a directory that already
//!   looks like `$GIT_DIR` (has `HEAD` + objects via common dir) as bare.
//! - Resolve `commondir` / `$GIT_COMMON_DIR` for linked worktrees.
//! - Compose [`FilesystemGitStore`] on `$GIT_COMMON_DIR/objects` and
//!   [`FilesystemRefStore`] with dual-root when linked.
//! - Resolve `HEAD` → OID via refs; optional [`Repository::get_object`] through
//!   the store facade; [`Repository::index_path`] / [`Repository::work_tree`].
//!
//! # Not claimed
//!
//! - CELIR (excluded), lease API, pack, CLI porcelain orchestration, remotes
//!
//! Primary: <https://git-scm.com/docs/gitrepository-layout>
//! Cite: `.spec/plan/20261108090648-m3-refs-index-repo.plan.md`,
//! `.spec/plan/20261109022956-worktree-submodule-residual.plan.md`,
//! `.spec/sot/crate-architecture.sot.md`
//! No `gix`.

#![forbid(unsafe_code)]

mod ancestry;
mod attribute_lines;
mod config_place;
mod discover;
mod disk;
mod error;
mod index_settings;
mod index_stand_in;
mod named_index;
mod path_merge;
mod repo;
mod tree;
mod wildmatch;
mod work_tree;

pub use ancestry::{
    CommitGraph, ancestor_set, first_parent_set, is_ancestor_first_parent, merge_base_oid,
    merge_bases, merge_bases_of_many,
};
pub use arks_config::{config_bool, config_number};
pub use attribute_lines::{AttrValue, AttributeLines, read_attribute_file};
pub use config_place::config_place;
pub use discover::{
    Discovery, GitDirKind, discover, discover_git_dir, parse_commondir, parse_gitdir_file,
    read_git_file, resolve_common_dir, resolved_path,
};
pub use disk::DiskAbilities;
pub use error::RepoError;
pub use index_settings::IndexSettings;
pub use index_stand_in::IndexStandIn;
pub use named_index::{index_file_for_made, index_file_for_started_in};
pub use path_merge::{PathEntries, PathMergeStop, commit_entries, merge_commit_paths, merge_paths};
pub use repo::{NEWER_FORMAT_VERSION, Repository, check_own_config};
pub use tree::{commit_tree_map, flatten_tree, flatten_tree_entries, head_blob_map, tree_blob_map};
pub use wildmatch::wildmatch;
pub use work_tree::{
    CoreLayout, GitDirReached, ResolvedWorkTree, WorkTreeRequest, is_bare, resolve_work_tree,
    without_verbatim_prefix,
};
