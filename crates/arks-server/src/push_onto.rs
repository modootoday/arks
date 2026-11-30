//! Server-Side Atomic In-Memory `K-Merge` Push-Rebase (`arks push --onto <target>`).
//!
//! Eliminates N-agent push-race rejection storms without requiring client-side
//! pull-rebase-retry loops:
//! 1. Acquires a per-repository serialization lock for the atomic rebase+CAS window.
//! 2. Ingests the client's Git packfile & optional `KineticEnvelope`s into the ODB/K-Store.
//! 3. Enforces the fail-closed conflict fence (unless `allow_conflicts = true`).
//! 4. Rebases the pushed commit stack in memory atop the live target branch tip via
//!    `K-Merge` algebraic lattice (`KineticStore::rebase_commit_algebraic`).
//! 5. Rejects cleanly with HTTP 409 + structured `PathConflict` list if a genuine overlap
//!    conflict occurs (leaving the target ref untouched).
//! 6. Atomically advances `target_ref` and records a `K-Journal` operation on clean land.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.3.

use crate::push_policy::Pusher;
use crate::ref_gate::{GatedRefUpdate, acquire_repo_ref_lock, apply_gated_ref_update_locked};
use arks_kinetic::{
    KineticEnvelope, KineticStore, MutationCause, PathConflict, ResolverRegistry, SameChangePolicy,
};
use arks_oid::Oid;
use arks_pack::DecodedPack;
use arks_repo::Repository;
use arks_store::ObjectStore;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Request payload for `POST /api/v1/kinetic/push-onto`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushOntoRequest {
    /// Target branch or full ref name (e.g., `"main"` or `"refs/heads/main"`).
    pub target_ref: String,
    /// Client's expected base commit OID hex (the ancestor beneath `commit_oids[0]`).
    /// `None` when initializing an unborn branch.
    #[serde(default)]
    pub old_base_oid: Option<String>,
    /// Ordered bottom-to-top stack of commit OIDs to land onto `target_ref`.
    pub commit_oids: Vec<String>,
    /// Optional base64-encoded Git packfile carrying commit/tree/blob objects not yet on server.
    #[serde(default)]
    pub pack_b64: String,
    /// Optional client `KineticEnvelope`s preserving `ChangeUid` & `ProvenanceHeader`.
    #[serde(default)]
    pub envelopes: Vec<KineticEnvelope>,
    /// Actor identity recorded on server-side rebase lineage edges and `K-Journal`.
    #[serde(default)]
    pub actor: Option<String>,
    /// Fail-closed by default; when `false`, any existing or newly introduced conflict rejects 409.
    #[serde(default)]
    pub allow_conflicts: bool,
}

/// Mapping of one client commit OID to its landed commit OID on the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewrittenCommit {
    pub old_oid: String,
    pub new_oid: String,
    pub change_uid: String,
}

/// Structured result of an atomic `push --onto` attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushOntoResult {
    pub ok: bool,
    /// `"landed"` | `"conflict"` | `"error"`
    pub status: String,
    pub target_ref: String,
    pub previous_tip: Option<String>,
    pub new_tip: Option<String>,
    pub rebased: bool,
    pub rewritten: Vec<RewrittenCommit>,
    #[serde(default)]
    pub conflicted_commit: Option<String>,
    #[serde(default)]
    pub conflicts: Vec<PathConflict>,
    #[serde(default)]
    pub message: Option<String>,
}

/// Validate and normalize a target branch or full ref name.
pub fn normalize_target_ref(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return Err(format!("invalid target_ref `{trimmed}`"));
    }
    if trimmed.starts_with("refs/") {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("refs/heads/{trimmed}"))
    }
}

/// Execute atomic server-side in-memory `K-Merge` push-rebase against `git_dir`
/// as a local pusher.
///
/// Returns `(http_status_code, PushOntoResult)`:
/// - `200` on clean atomic land
/// - `400` on malformed request / bad pack
/// - `403` on policy / archived / hook refusal
/// - `409` on genuine algebraic conflict or non-bare checkout refusal (target ref remains untouched)
/// - `412` on missing required attestation
pub fn execute_push_onto(git_dir: &Path, req: &PushOntoRequest) -> (u16, PushOntoResult) {
    execute_push_onto_as(git_dir, req, &Pusher::local())
}

/// Execute atomic server-side in-memory `K-Merge` push-rebase against `git_dir`
/// with an explicit authenticated [`Pusher`] identity routed through [`crate::ref_gate`].
pub fn execute_push_onto_as(
    git_dir: &Path,
    req: &PushOntoRequest,
    pusher: &Pusher,
) -> (u16, PushOntoResult) {
    let target_ref = match normalize_target_ref(&req.target_ref) {
        Ok(r) => r,
        Err(msg) => return (400, err_result(&req.target_ref, msg)),
    };
    if target_ref == "refs/arks" || target_ref.starts_with("refs/arks/") {
        return (
            403,
            err_result(
                &target_ref,
                format!("ref `{target_ref}` is reserved for internal arks metadata"),
            ),
        );
    }
    if req.commit_oids.is_empty() {
        return (
            400,
            err_result(&target_ref, "commit_oids must contain at least one commit"),
        );
    }

    let parsed_commits: Result<Vec<Oid>, _> = req
        .commit_oids
        .iter()
        .map(|h| Oid::from_hex(h.trim()))
        .collect();
    let commit_oids = match parsed_commits {
        Ok(v) => v,
        Err(e) => {
            return (
                400,
                err_result(&target_ref, format!("invalid commit_oid: {e}")),
            );
        }
    };
    let old_base_oid = match req
        .old_base_oid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(hex) => match Oid::from_hex(hex) {
            Ok(o) => Some(o),
            Err(e) => {
                return (
                    400,
                    err_result(&target_ref, format!("invalid old_base_oid: {e}")),
                );
            }
        },
        None => None,
    };

    // Decode packfile BEFORE taking the per-repo critical-section lock to maximize concurrency.
    let pack_bytes = if req.pack_b64.trim().is_empty() {
        Vec::new()
    } else {
        match base64::engine::general_purpose::STANDARD.decode(req.pack_b64.trim()) {
            Ok(b) => b,
            Err(e) => {
                return (
                    400,
                    err_result(&target_ref, format!("invalid pack_b64: {e}")),
                );
            }
        }
    };

    let Ok(mut repo) = Repository::open(git_dir) else {
        return (
            500,
            err_result(&target_ref, "repository could not be opened"),
        );
    };

    // Serialize rebase + ref CAS per repository across threads and OS processes.
    let guard = match acquire_repo_ref_lock(repo.common_dir()) {
        Ok(g) => g,
        Err(msg) => return (500, err_result(&target_ref, msg)),
    };

    // Re-open inside the lock to see fresh pack/ref state written by prior waiters.
    if let Ok(fresh) = Repository::open(git_dir) {
        repo = fresh;
    }

    // Fail closed early before mutating ODB or Kinetic sidecar if archived or corrupt.
    let fstore = crate::web_ui::store::ForgeStore::load_shared(repo.common_dir());
    if fstore.corrupt {
        return (
            500,
            err_result(
                &target_ref,
                "forge store is corrupted; refusing push-onto (fail-closed)",
            ),
        );
    }
    if fstore.archived {
        return (
            403,
            err_result(&target_ref, "repository is archived (read-only)"),
        );
    }

    if !pack_bytes.is_empty() {
        if !pack_bytes.starts_with(b"PACK") {
            return (
                400,
                err_result(
                    &target_ref,
                    "pack_b64 payload does not start with PACK header",
                ),
            );
        }
        let format = repo.object_format();
        let decoded = match DecodedPack::decode(&pack_bytes, format) {
            Ok(d) => d,
            Err(e) => {
                return (
                    400,
                    err_result(&target_ref, format!("pack decode failed: {e}")),
                );
            }
        };
        for obj in decoded.objects {
            if let Err(e) = repo.store_mut().put(format, &obj.object) {
                return (
                    500,
                    err_result(&target_ref, format!("object ingest failed: {e}")),
                );
            }
        }
    }

    // Verify all requested commits exist in the ODB now.
    for oid in &commit_oids {
        if repo.get_object(oid).is_err() {
            return (
                400,
                err_result(
                    &target_ref,
                    format!(
                        "commit `{}` missing from pack and server store",
                        oid.to_hex()
                    ),
                ),
            );
        }
    }

    let kstore = match KineticStore::open(repo.common_dir()) {
        Ok(k) => k,
        Err(e) => return (500, err_result(&target_ref, format!("kstore open: {e}"))),
    };

    // Persist client envelopes before checking conflict fence.
    for env in &req.envelopes {
        if let Err(e) = kstore.put_envelope(env) {
            return (
                500,
                err_result(&target_ref, format!("envelope persist failed: {e}")),
            );
        }
    }

    // Fail-closed push conflict fence on incoming commits.
    if let Err(e) = kstore.push_fence_check(&commit_oids, req.allow_conflicts) {
        return (
            409,
            PushOntoResult {
                ok: false,
                status: "conflict".into(),
                target_ref,
                previous_tip: repo
                    .refs()
                    .resolve(&req.target_ref)
                    .ok()
                    .map(|o| o.to_hex()),
                new_tip: None,
                rebased: false,
                rewritten: Vec::new(),
                conflicted_commit: commit_oids.first().map(|o| o.to_hex()),
                conflicts: Vec::new(),
                message: Some(e.to_string()),
            },
        );
    }

    let actor = req
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("push-onto");
    let resolvers = ResolverRegistry::default();
    let live_tip = repo.refs().resolve(&target_ref).ok();

    let mut rewritten = Vec::with_capacity(commit_oids.len());
    let mut did_rebase = false;

    let final_tip = match live_tip {
        None => {
            // Unborn target branch: land stack directly without rebase.
            for oid in &commit_oids {
                let env = match kstore.get_or_synth_envelope(&repo, oid) {
                    Ok(e) => e,
                    Err(e) => return (500, err_result(&target_ref, e.to_string())),
                };
                rewritten.push(RewrittenCommit {
                    old_oid: oid.to_hex(),
                    new_oid: oid.to_hex(),
                    change_uid: env.change_uid.to_base32(),
                });
            }
            match commit_oids.last().copied() {
                Some(last) => last,
                None => return (400, err_result(&target_ref, "empty commit_oids")),
            }
        }
        Some(current_tip) => {
            if old_base_oid == Some(current_tip) {
                // Fast-forward: nobody landed concurrently since the client fetched.
                for oid in &commit_oids {
                    let env = match kstore.get_or_synth_envelope(&repo, oid) {
                        Ok(e) => e,
                        Err(e) => return (500, err_result(&target_ref, e.to_string())),
                    };
                    rewritten.push(RewrittenCommit {
                        old_oid: oid.to_hex(),
                        new_oid: oid.to_hex(),
                        change_uid: env.change_uid.to_base32(),
                    });
                }
                match commit_oids.last().copied() {
                    Some(last) => last,
                    None => return (400, err_result(&target_ref, "empty commit_oids")),
                }
            } else {
                // Concurrent advance detected -> atomic in-memory K-Merge rebase onto `current_tip`!
                did_rebase = true;
                let mut prev_old_base = match old_base_oid {
                    Some(base) => base,
                    None => {
                        // Fall back to first parent of bottom pushed commit.
                        match first_parent_oid(&repo, &commit_oids[0]) {
                            Some(p) => p,
                            None => current_tip,
                        }
                    }
                };
                let mut cur_new_base = current_tip;

                for commit_oid in &commit_oids {
                    let (new_oid, new_env, outcome) = match kstore.rebase_commit_algebraic(
                        &mut repo,
                        commit_oid,
                        &prev_old_base,
                        &cur_new_base,
                        actor,
                        MutationCause::Rebase,
                        SameChangePolicy::Accept,
                        &resolvers,
                        true,
                    ) {
                        Ok(res) => res,
                        Err(e) => {
                            return (
                                500,
                                err_result(&target_ref, format!("server rebase failed: {e}")),
                            );
                        }
                    };

                    let has_conflicts = outcome
                        .conflict_manifest
                        .as_ref()
                        .is_some_and(|m| !m.is_empty());
                    if has_conflicts && !req.allow_conflicts {
                        let conflicts = outcome
                            .conflict_manifest
                            .map(|m| m.paths)
                            .unwrap_or_default();
                        return (
                            409,
                            PushOntoResult {
                                ok: false,
                                status: "conflict".into(),
                                target_ref,
                                previous_tip: Some(current_tip.to_hex()),
                                new_tip: None,
                                rebased: true,
                                rewritten,
                                conflicted_commit: Some(commit_oid.to_hex()),
                                conflicts,
                                message: Some(
                                    "server-side K-Merge detected overlapping edits; target ref left unchanged"
                                        .into(),
                                ),
                            },
                        );
                    }

                    rewritten.push(RewrittenCommit {
                        old_oid: commit_oid.to_hex(),
                        new_oid: new_oid.to_hex(),
                        change_uid: new_env.change_uid.to_base32(),
                    });
                    prev_old_base = *commit_oid;
                    cur_new_base = new_oid;
                }
                cur_new_base
            }
        }
    };

    // Atomically validate rules/policy/hooks/non-bare, advance target ref (CAS against live_tip),
    // and execute post-receive side effects (update_server_info, K-Journal reconcile, webhooks, CI).
    let gate_upd = GatedRefUpdate {
        refname: target_ref.clone(),
        old_oid: live_tip,
        new_oid: Some(final_tip),
        allow_non_ff: false,
        pusher: pusher.clone(),
        allow_internal_arks_ref: false,
        trigger_ci: true,
    };
    if let Err(rej) = apply_gated_ref_update_locked(&mut repo, &gate_upd, &guard) {
        return (rej.http_status(), err_result(&target_ref, rej.message()));
    }

    (
        200,
        PushOntoResult {
            ok: true,
            status: "landed".into(),
            target_ref,
            previous_tip: live_tip.map(|o| o.to_hex()),
            new_tip: Some(final_tip.to_hex()),
            rebased: did_rebase,
            rewritten,
            conflicted_commit: None,
            conflicts: Vec::new(),
            message: None,
        },
    )
}

fn first_parent_oid(repo: &Repository, commit_oid: &Oid) -> Option<Oid> {
    let raw = repo.get_object(commit_oid).ok()?;
    let commit = arks_object::Commit::decode(&raw.payload).ok()?;
    commit.parents.first().copied()
}

fn err_result(target_ref: &str, msg: impl Into<String>) -> PushOntoResult {
    PushOntoResult {
        ok: false,
        status: "error".into(),
        target_ref: target_ref.to_string(),
        previous_tip: None,
        new_tip: None,
        rebased: false,
        rewritten: Vec::new(),
        conflicted_commit: None,
        conflicts: Vec::new(),
        message: Some(msg.into()),
    }
}
