//! `arks-kinetic` — Ring 4-5 Clean-Room Kinetic Engine for `arks v2.0`.
//!
//! Pillars implemented in Wave 1:
//! - **Pillar 1 (`K-Store`):** Dual-Plane `.git` + `.git/arks/kinetic/` sidecar storage,
//!   stable 128-bit `ChangeUid` (Crockford Base32), `KineticEnvelope`, portable
//!   `refs/notes/arks/meta` history notes, `Arks-Change-Id` trailers, GC keep-refs,
//!   and external stock-`git` reconciliation.
//! - **Pillar 2 (`K-Merge`):** Algebraic Signed-Multiset Conflict Lattice with exact
//!   cancellation, revert identity, lazy subtree traversal, Myers hunk lattice,
//!   deterministic `.arks/resolvers.toml` resolvers, and Clean Git Materialization
//!   Projection (zero `.jjconflict-*` dummy trees; `git fsck --full --strict` clean).
//! - **Pillar 3 (`K-Journal`):** Lock-free MVCC Operation DAG, commutative/associative
//!   CRDT 3-way view convergence, universal `undo`/`restore`/`revert`/`--at-op`,
//!   and bounded `gc_journal` compaction.
//!
//! Clean-room IP lock: `Apache-2.0 OR MIT`, zero `gix`, zero CELIR, zero `git`/`gh` spawns.
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md`,
//! `.spec/sot/arks-repository-layout-and-history-preservation.sot.md`,
//! `.spec/adr/20261129153000-*.adr.md`.

#![forbid(unsafe_code)]

pub mod absorb;
pub mod ast_merge;
pub mod atomic;
pub mod attest;
pub mod bookmark;
pub mod conflict;
pub mod cow_ws;
pub mod dag;
pub mod dirstate_v2;
pub mod dsse;
pub mod envelope;
pub mod error;
pub mod format;
mod index_beside;
pub mod intent_graph;
pub mod journal;
pub mod lanes;
pub mod mem_ws;
pub mod notes_history;
pub mod resolvers;
pub mod snapshot;
pub mod store;
pub mod views;

pub use absorb::{
    AbsorbOutcome, AbsorbPlan, AbsorbedHunk, UnattributedHunk, apply_absorb, plan_absorb,
    write_flat_tree,
};
pub use ast_merge::{AstLanguage, SymbolSpan, extract_symbols, merge_ast_semantic};
pub use atomic::{clean_orphan_tmp_files, sync_parent_dir, write_content_addressed_sharded};
pub use attest::{
    AttestationSpec, ConfinementAttestation, MAX_ATTESTATION_LOG_BYTES, VerificationAttestation,
    attestation_logs_dir, format_bounded_output_bytes, has_valid_confined_attestation,
    has_valid_signed_attestation, list_attestations, load_attestation, record_attestation,
    record_attestation_with_dsse, record_attestation_with_log,
    record_attestation_with_log_and_confinement, record_signed_attestation, save_attestation_log,
    verified_commit_and_change_sets, verify_attestation_chain,
};
pub use bookmark::*;
pub use conflict::{
    AlgebraicMergeOutcome, ConflictExpr, ConflictManifest, DetectedRename, EntryTerm,
    GitlinkAncestorFn, GitlinkMergePolicy, PathConflict, SameChangePolicy, TextMergeResult,
    find_all_lcas, merge_commits_with_lcas, merge_text_algebraic, merge_text_three_way,
    merge_trees_algebraic, merge_trees_algebraic_with_gitlink_policy, similarity_percent,
};
pub use cow_ws::{
    SHARE_CACHE_DIR_NAME, ShareCacheConfig, SparseProfile, WorkspaceOverlayMetadata,
    WorkspaceRecord, WorkspaceShareCacheMetadata, WorkspaceTier, bind_shared_cache,
    bind_worktree_ignored_overlay, collect_managed_link_paths_for_worktree,
    default_share_cache_dirs, list_workspace_records, load_workspace_overlay_paths,
    load_workspace_record, load_workspace_share_cache, materialize_sparse_cone,
    materialize_sparse_cone_with_symlinks, register_managed_info_excludes, remove_workspace_record,
    save_workspace_overlay_paths, save_workspace_record, save_workspace_share_cache,
    share_cache_store_parent, shared_cache_root_for_repo, spawn_in_memory_workspace,
    unlink_overlay_links, validate_share_cache_rel_path,
};
pub use dag::{DagNode, DagSegmentHeader, KineticDag, KineticDagView, PathBloom};
pub use dirstate_v2::{
    CachedBlobEntry, DirMerkleNode, DirstateEntryKind, DirstateScanReport, DirstateV2,
    DirstateV2View, FileStatRecord,
};
pub use dsse::{
    DsseEnvelope, DsseSignature, IN_TOTO_PAYLOAD_TYPE, IN_TOTO_STATEMENT_TYPE,
    SIGSTORE_BUNDLE_MEDIA_TYPE, SLSA_PROVENANCE_V1_TYPE, SigstoreBundle, VerifiedDsseAttestation,
    dsse_pae, ed25519_key_id, parse_ed25519_verifying_key, sign_attestation_dsse,
    to_sigstore_bundle, verify_attestation_dsse, verify_sigstore_bundle_dsse,
};
pub use envelope::{
    ActorKind, CHANGE_ID_TRAILER_KEY, ChangeUid, KineticEnvelope, MutationCause, MutationEdge,
    ProvenanceHeader, Visibility, extract_change_id_trailer, strip_change_id_trailers,
    upsert_change_id_trailer,
};
pub use error::KineticError;
pub use format::{
    KINETIC_FORMAT_DISABLED_MARKER, KINETIC_FORMAT_MARKER, attestations_dir, conflicts_dir,
    dag_dir, disable_kinetic_marker, ensure_kinetic_layout, format_path, is_kinetic_enabled,
    is_two_hex_dir_name, journal_dir, journal_heads_dir, journal_ops_dir, journal_views_dir,
    kinetic_root, kmeta_dir, lanes_dir, list_object_files, meta_dir, purge_kinetic_sidecar,
    resolve_object_path, sharded_object_path, workspaces_dir,
};
pub use index_beside::{index_before_a_change, lock_and_read_index, note_index};
pub use intent_graph::{
    SemanticIntentGraph, SymbolGuidedMergeOutcome, changed_symbols_between,
    merge_files_with_symbol_leases,
};
pub use journal::{
    GcJournalReport, JournalIntegrityReport, Operation, OperationJournal, RefState, RepoView,
    UndoPreview, WorkspaceView, WriterPinGuard,
};
pub use lanes::*;
pub use mem_ws::{
    InMemoryWorkspace, OverlayDiffEntry, OverlayEdit, apply_overlay_to_tree, lookup_tree_path,
};
pub use notes_history::{
    HISTORY_NOTES_REF, HISTORY_NOTES_SCHEMA, HistoryExportReport, HistoryImportReport,
    HistoryMergeReport, PortableAttestationSummary, PortableCommitHistoryNote, count_history_notes,
    export_kinetic_history_to_notes, import_kinetic_history_from_notes, is_commit_ancestor,
    merge_history_notes_refs, mirror_envelope_to_notes, read_commit_history_note,
    write_commit_history_note,
};
pub use resolvers::{ResolverKind, ResolverRegistry, ResolverRule, glob_match};
pub use snapshot::{
    DEFAULT_MAX_AUTO_TRACK_BYTES, OversizedFile, SecretFinding, SecretGuardMode, SnapshotPolicy,
    SnapshotReport, detect_secret, is_path_gitignored, is_submodule_commit_ancestor,
    resolve_submodule_gitdir, resolve_submodule_head, snapshot_working_copy,
    write_incremental_tree,
};
pub use store::{
    ExternalReconcileReport, IntegrityFinding, KEEP_REF_PREFIX, KineticCommitSpec, KineticStore,
    StoreIntegrityReport, list_remote_head_refs, resolve_symbolic_ref_target,
};
pub use views::{
    VIEW_BLOBS_DIR_NAME, VIEW_ID_LEN, VIEW_LOCK_SLUG_PREFIX, VIEW_NON_RECORD_DIR_NAMES,
    VIEW_RECORD_FILE_NAME, VIEW_SHARED_DIR_NAME, VIEW_STORE_DIR_NAME, VIEWS_DIR_NAME, is_view_id,
    is_view_lock_file_name, is_view_record_dir, list_view_dirs_without_record,
    list_view_lock_files, list_view_record_dirs, refuse_purge_while_views_exist, view_blobs_dir,
    view_path_refusal_note, views_root,
};
