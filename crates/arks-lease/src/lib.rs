//! arks-lease — default product lease runtime (M10 / Phase E) + L3 claimed-shape pipeline (M23)
//! + pure Zero-FS / Zero-Net / Zero-Process WASM-compatible conflict & merge-order rules.
//!
//! # Layers
//! - **Pure Core (`--no-default-features` / `--features wasm`)**: [`rules`], [`github_app_rules`], [`trailers`], [`wasm_api`], [`LeaseError`]
//! - **L1** `LeaseManager` (`fs`): in-process grant / release / expire / inspect / list
//! - **L2** `DurableLeaseStore` (`fs`): durable under `$GIT_DIR/arks/leases/`
//! - **L3** claimed shape (`pipeline`, `fs`): parallel prep + lease + ordered Git-lock batch apply
//! - **Valve** `WriterMode::HighConcurrency` (`fs`): opt-in claimed shape (**Claimed** after M23 unlock)
//!
//! # Lease ≠ skip Git locks
//! On Git-compat paths, holding a product lease is **additive**. Callers MUST
//! still use `arks-refs` / `arks-index` lock APIs (`*.lock`, `index.lock`).
//! The L3 pipeline still takes Git lock bytes in the short apply CS.
//!
//! Cite: `.spec/sot/arks-lease.sot.md`, `.spec/adr/20261109194200-…adr.md`,
//! `.spec/adr/20261110074000-…adr.md` (M26 shared-index / G34).
//! No `gix`. No CELIR ObjectStore. No forge.

#![forbid(unsafe_code)]

#[cfg(feature = "fs")]
mod durable;
mod error;
pub mod github_app_rules;
#[cfg(feature = "fs")]
pub mod intent;
#[cfg(feature = "fs")]
mod manager;
#[cfg(feature = "fs")]
mod mode;
#[cfg(all(feature = "fs", not(target_arch = "wasm32")))]
pub mod pipeline;
#[cfg(feature = "fs")]
mod resource;
pub mod rules;
#[cfg(all(feature = "fs", not(target_arch = "wasm32")))]
pub mod shared_index;
pub mod trailers;
#[cfg(feature = "fs")]
mod types;
pub mod wasm_api;

#[cfg(feature = "fs")]
pub use durable::{
    CrossStoreLeaseLocks, DurableLeaseStore, LEASES_REL, LEGACY_V1_LEASES_REL,
    acquire_cross_store_lease_locks, durable_leases_path, leases_dir, legacy_v1_leases_path,
};
pub use error::LeaseError;
#[cfg(feature = "fs")]
pub use intent::{INTENT_LEASES_REL, IntentLeaseStore, intent_leases_path};
#[cfg(feature = "fs")]
pub use manager::LeaseManager;
#[cfg(feature = "fs")]
pub use mode::WriterSession;
#[cfg(all(feature = "fs", not(target_arch = "wasm32")))]
pub use pipeline::{
    BatchApplyReceipt, PrepItem, PreparedObject, TipUpdate, apply_batch, materialize_objects,
    objects_dir, prep_hash, prep_hash_parallel, shard_refns, shard_worktree,
};
#[cfg(feature = "fs")]
pub use resource::{
    PREFIX_DOMAIN_SUBMODULE, PREFIX_DOMAIN_WORKTREE, PREFIX_HOOK, PREFIX_INDEX, PREFIX_MAINT,
    PREFIX_REFNS, domain_submodule, domain_worktree, hook_scope, index_scope, is_typed,
    maint_scope, refns,
};
pub use rules::{
    IntentConflictDiagnostic, IntentLeaseRecord, MergeCandidate, MergeOrderPlan,
    PREFIX_INTENT_CHANGE, PREFIX_INTENT_PATH, PREFIX_INTENT_SYMBOL, SymbolLeaseRef,
    check_intent_conflicts_pure, compute_merge_order, intent_change, intent_path, intent_symbol,
    normalize_rel_prefix, parse_symbol_ref, path_prefixes_overlap, validate_rel_prefix,
};
#[cfg(all(feature = "fs", not(target_arch = "wasm32")))]
pub use shared_index::{
    SHARED_INDEX_RESOURCE, SharedIndexWriteReceipt, apply_shared_index_entries,
    shared_index_resource, try_grant_shared_index,
};
pub use trailers::{
    CloneFreeTrailers, format_clone_free_trailers, is_valid_stable_change_id, is_valid_stack_id,
    parse_clone_free_trailers, visit_unmasked_trailer_lines,
};
#[cfg(feature = "fs")]
pub use types::{LeaseRecord, ResourceId, WriterMode, expiry_from, now_ms, system_time_to_ms};
pub use wasm_api::{
    MAX_WASM_JSON_INPUT_BYTES, PolicyGateJsonRequest, evaluate_lease_guard_json,
    evaluate_policy_gate_json, match_glob_path, parse_clone_free_trailers_json,
};

#[cfg(all(test, feature = "fs", not(target_arch = "wasm32")))]
mod tests;
