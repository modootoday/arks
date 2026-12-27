//! Server-Side Atomic In-Memory `K-Merge` Push-Rebase (`arks push --onto <target>`).
//!
//! Eliminates N-agent push-race rejection storms without requiring client-side
//! pull-rebase-retry loops:
//! 1. Validates inputs and runs a fast fail-closed `ForgeStore` (`corrupt`/`archived`)
//!    pre-check before touching `.git/objects`.
//! 2. Decodes the client's Git packfile and writes content-addressed objects into `.git/objects`
//!    **outside** the per-repository ref lock (deferring thin-pack decode once into the lock
//!    only if an external delta base is concurrently landing).
//! 3. Acquires the per-repository `RefUpdateGate` lock strictly for re-opening fresh repo state,
//!    re-checking `ForgeStore`, persisting `KineticEnvelope`s, conflict-fence validation,
//!    in-memory `K-Merge` rebase (`KineticStore::rebase_commit_algebraic`), and atomic CAS ref
//!    advance (`apply_gated_ref_update_locked`).
//! 4. Rejects cleanly with HTTP 409 + structured `PathConflict` list if a genuine overlap
//!    conflict occurs (leaving the target ref untouched).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.3.

use crate::push_policy::Pusher;
use crate::ref_gate::{GatedRefUpdate, acquire_repo_ref_lock, apply_gated_ref_update_locked};
use arks_kinetic::{
    KineticEnvelope, KineticStore, MutationCause, PathConflict, ResolverRegistry, SameChangePolicy,
};
use arks_oid::Oid;
use arks_pack::{DecodedPack, PackError};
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

    // Base64-decode packfile BEFORE taking the per-repo critical-section lock.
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

    // Fast fail-closed pre-check before touching `.git/objects` so corrupt or archived
    // repositories never write loose objects to disk.
    if let Some(resp) = check_forge_store_writable(repo.common_dir(), &target_ref) {
        return resp;
    }

    // Perform heavy packfile decoding and idempotent content-addressed ODB persistence
    // OUTSIDE `acquire_repo_ref_lock` so concurrent pushers never block each other during
    // zlib inflate, delta application, and loose-object writes.
    let mut deferred_thin_pack = false;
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
        match DecodedPack::decode_with_external_base(&pack_bytes, format, |base| {
            repo.get_object(base).ok()
        }) {
            Ok(decoded) => {
                if let Some(resp) = ingest_decoded_pack(&mut repo, decoded, &target_ref) {
                    return resp;
                }
            }
            Err(PackError::DeltaBaseMissing) => {
                // A concurrent `push --onto` may be landing the external base object right now;
                // defer thin-pack decode once into the critical section after re-opening `repo`.
                deferred_thin_pack = true;
            }
            Err(e) => {
                return (
                    400,
                    err_result(&target_ref, format!("pack decode failed: {e}")),
                );
            }
        }
    }

    // Serialize rebase + ref CAS per repository across threads and OS processes.
    let guard = match acquire_repo_ref_lock(repo.common_dir()) {
        Ok(g) => g,
        Err(msg) => return (500, err_result(&target_ref, msg)),
    };

    // Re-open inside the lock so `loose_dir_mask`, pack indices, and refs reflect both
    // our unlocked ODB writes and any objects/refs landed by prior lock holders.
    repo = match Repository::open(git_dir) {
        Ok(fresh) => fresh,
        Err(_) => {
            return (
                500,
                err_result(&target_ref, "repository could not be re-opened"),
            );
        }
    };

    // Re-verify `ForgeStore` under lock in case the repo was archived or corrupted concurrently.
    if let Some(resp) = check_forge_store_writable(repo.common_dir(), &target_ref) {
        return resp;
    }

    if deferred_thin_pack {
        let format = repo.object_format();
        let decoded = match DecodedPack::decode_with_external_base(&pack_bytes, format, |base| {
            repo.get_object(base).ok()
        }) {
            Ok(d) => d,
            Err(e) => {
                return (
                    400,
                    err_result(&target_ref, format!("pack decode failed: {e}")),
                );
            }
        };
        if let Some(resp) = ingest_decoded_pack(&mut repo, decoded, &target_ref) {
            return resp;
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
        let previous_tip = repo.refs().resolve(&target_ref).ok().map(|o| o.to_hex());
        return (
            409,
            PushOntoResult {
                ok: false,
                status: "conflict".into(),
                target_ref,
                previous_tip,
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
                        // Fall back to first parent of bottom pushed commit. One without
                        // parent adds all of its files, whatever stands here.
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

fn check_forge_store_writable(
    common_dir: &Path,
    target_ref: &str,
) -> Option<(u16, PushOntoResult)> {
    let fstore = crate::web_ui::store::ForgeStore::load_shared(common_dir);
    if fstore.corrupt {
        return Some((
            500,
            err_result(
                target_ref,
                "forge store is corrupted; refusing push-onto (fail-closed)",
            ),
        ));
    }
    if fstore.archived {
        return Some((
            403,
            err_result(target_ref, "repository is archived (read-only)"),
        ));
    }
    None
}

fn ingest_decoded_pack(
    repo: &mut Repository,
    decoded: DecodedPack,
    target_ref: &str,
) -> Option<(u16, PushOntoResult)> {
    let format = repo.object_format();
    for obj in decoded.objects {
        if let Err(e) = repo.store_mut().put(format, &obj.object) {
            return Some((
                500,
                err_result(target_ref, format!("object ingest failed: {e}")),
            ));
        }
    }
    None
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

#[cfg(test)]
mod tests {
    use super::*;
    use arks_kinetic::ChangeUid;
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_pack::EncodedPack;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    fn test_signature(ts: i64) -> Signature {
        Signature {
            name: "test".into(),
            email: "test@example.invalid".into(),
            timestamp: ts,
            timezone: "+0000".into(),
        }
    }

    fn init_bare_repo(root: &Path) -> (Repository, Oid) {
        fs::create_dir_all(root.join("objects")).unwrap();
        fs::create_dir_all(root.join("refs/heads")).unwrap();
        fs::write(root.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(root.join("config"), b"[core]\n\tbare = true\n").unwrap();
        let mut repo = Repository::open(root).unwrap();
        let fmt = repo.object_format();
        let blob_oid = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, b"base\n".to_vec()))
            .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree {
                        entries: vec![TreeEntry {
                            mode: TreeMode::File,
                            name: "base.txt".into(),
                            oid: blob_oid,
                        }],
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        let sig = test_signature(1_700_000_000);
        let commit_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree: tree_oid,
                        parents: Vec::new(),
                        author: sig.clone(),
                        committer: sig,
                        gpgsig: None,
                        message: "init\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &commit_oid, None)
            .unwrap();
        (repo, commit_oid)
    }

    fn build_unpacked_commit_bundle(
        repo: &Repository,
        parent: Oid,
        file_name: &str,
        file_bytes: &[u8],
        msg: &str,
    ) -> (Oid, Oid, Oid, String) {
        let fmt = repo.object_format();
        let blob = RawObject::new(ObjectKind::Blob, file_bytes.to_vec());
        let blob_oid = blob.oid(fmt).unwrap();

        let tree_bytes = Tree {
            entries: vec![TreeEntry {
                mode: TreeMode::File,
                name: file_name.to_string(),
                oid: blob_oid,
            }],
        }
        .encode()
        .unwrap();
        let tree = RawObject::new(ObjectKind::Tree, tree_bytes);
        let tree_oid = tree.oid(fmt).unwrap();

        let sig = test_signature(1_700_000_100);
        let commit_bytes = Commit {
            tree: tree_oid,
            parents: vec![parent],
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: msg.to_string(),
        }
        .encode()
        .unwrap();
        let commit = RawObject::new(ObjectKind::Commit, commit_bytes);
        let commit_oid = commit.oid(fmt).unwrap();

        let encoded = EncodedPack::from_undeltified(fmt, &[blob, tree, commit]).unwrap();
        let pack_b64 = base64::engine::general_purpose::STANDARD.encode(&encoded.pack);
        (blob_oid, tree_oid, commit_oid, pack_b64)
    }

    fn loose_object_path(common_dir: &Path, oid: &Oid) -> PathBuf {
        let hex = oid.to_hex();
        common_dir.join("objects").join(&hex[..2]).join(&hex[2..])
    }

    #[test]
    fn unlocked_pack_decode_persists_objects_while_ref_lock_held() {
        let tmp = TempDir::new().unwrap();
        let (repo, base_oid) = init_bare_repo(tmp.path());
        let common_dir = repo.common_dir().to_path_buf();

        let (blob_oid, _tree_oid, commit_oid, pack_b64) = build_unpacked_commit_bundle(
            &repo,
            base_oid,
            "unlocked.txt",
            b"persisted-while-ref-lock-held\n",
            "unlocked pack commit\n",
        );

        let blob_path = loose_object_path(&common_dir, &blob_oid);
        let commit_path = loose_object_path(&common_dir, &commit_oid);
        assert!(!blob_path.exists());
        assert!(!commit_path.exists());

        // Thread A holds the per-repository RefUpdateGate lock.
        let guard = acquire_repo_ref_lock(&common_dir).unwrap();

        let req = PushOntoRequest {
            target_ref: "main".into(),
            old_base_oid: Some(base_oid.to_hex()),
            commit_oids: vec![commit_oid.to_hex()],
            pack_b64,
            envelopes: Vec::new(),
            actor: Some("agent-b".into()),
            allow_conflicts: false,
        };
        let git_dir_b = common_dir.clone();
        let handle = std::thread::spawn(move || execute_push_onto(&git_dir_b, &req));

        // Poll while Thread A STILL holds `guard`: Thread B MUST decode the packfile and
        // persist both the blob and commit loose objects into `.git/objects/` BEFORE `guard`
        // is released!
        let deadline = Instant::now() + Duration::from_secs(5);
        while !(blob_path.is_file() && commit_path.is_file()) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for unlocked pack decode to persist objects while ref lock held"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Verify the ref itself was NOT mutated while Thread A held the lock.
        let fresh_during_lock = Repository::open(&common_dir).unwrap();
        assert_eq!(
            fresh_during_lock.refs().resolve("refs/heads/main").unwrap(),
            base_oid
        );

        // Release Thread A's lock and verify Thread B lands cleanly with HTTP 200.
        drop(guard);
        let (status, res) = handle.join().unwrap();
        assert_eq!(status, 200, "unexpected push-onto result: {res:?}");
        assert!(res.ok);
        assert_eq!(res.status, "landed");
        assert_eq!(res.target_ref, "refs/heads/main");
        assert_eq!(
            res.previous_tip.as_deref(),
            Some(base_oid.to_hex().as_str())
        );
        assert_eq!(res.new_tip.as_deref(), Some(commit_oid.to_hex().as_str()));
        assert!(!res.rebased);

        let after = Repository::open(&common_dir).unwrap();
        assert_eq!(after.refs().resolve("refs/heads/main").unwrap(), commit_oid);
        assert_eq!(
            after.get_object(&blob_oid).unwrap().payload,
            b"persisted-while-ref-lock-held\n"
        );
    }

    #[test]
    fn archived_and_corrupt_precheck_rejects_without_writing_objects() {
        // 1. Archived repository -> 403 and zero loose objects written.
        {
            let tmp = TempDir::new().unwrap();
            let (repo, base_oid) = init_bare_repo(tmp.path());
            let common_dir = repo.common_dir().to_path_buf();

            crate::web_ui::store::ForgeStore::update(&common_dir, |s| {
                s.archived = true;
            })
            .unwrap();

            let (blob_oid, tree_oid, commit_oid, pack_b64) = build_unpacked_commit_bundle(
                &repo,
                base_oid,
                "archived.txt",
                b"must-not-write-archived\n",
                "archived reject\n",
            );
            let req = PushOntoRequest {
                target_ref: "main".into(),
                old_base_oid: Some(base_oid.to_hex()),
                commit_oids: vec![commit_oid.to_hex()],
                pack_b64,
                envelopes: Vec::new(),
                actor: Some("agent".into()),
                allow_conflicts: false,
            };

            let (status, res) = execute_push_onto(&common_dir, &req);
            assert_eq!(status, 403, "expected 403 for archived repo: {res:?}");
            assert!(!res.ok);
            assert!(!loose_object_path(&common_dir, &blob_oid).exists());
            assert!(!loose_object_path(&common_dir, &tree_oid).exists());
            assert!(!loose_object_path(&common_dir, &commit_oid).exists());
        }

        // 2. Corrupt ForgeStore -> 500 and zero loose objects written.
        {
            let tmp = TempDir::new().unwrap();
            let (repo, base_oid) = init_bare_repo(tmp.path());
            let common_dir = repo.common_dir().to_path_buf();

            let forge_dir = crate::web_ui::store::active_forge_dir(&common_dir);
            fs::create_dir_all(&forge_dir).unwrap();
            fs::write(forge_dir.join("store.json"), b"{corrupt forge json").unwrap();

            let (blob_oid, tree_oid, commit_oid, pack_b64) = build_unpacked_commit_bundle(
                &repo,
                base_oid,
                "corrupt.txt",
                b"must-not-write-corrupt\n",
                "corrupt reject\n",
            );
            let req = PushOntoRequest {
                target_ref: "main".into(),
                old_base_oid: Some(base_oid.to_hex()),
                commit_oids: vec![commit_oid.to_hex()],
                pack_b64,
                envelopes: Vec::new(),
                actor: Some("agent".into()),
                allow_conflicts: false,
            };

            let (status, res) = execute_push_onto(&common_dir, &req);
            assert_eq!(status, 500, "expected 500 for corrupt forge store: {res:?}");
            assert!(!res.ok);
            assert!(!loose_object_path(&common_dir, &blob_oid).exists());
            assert!(!loose_object_path(&common_dir, &tree_oid).exists());
            assert!(!loose_object_path(&common_dir, &commit_oid).exists());
        }
    }

    #[test]
    fn push_fence_rejection_resolves_normalized_target_ref() {
        let tmp = TempDir::new().unwrap();
        let (repo, base_oid) = init_bare_repo(tmp.path());
        let common_dir = repo.common_dir().to_path_buf();

        let (_blob_oid, _tree_oid, commit_oid, pack_b64) = build_unpacked_commit_bundle(
            &repo,
            base_oid,
            "conflict.txt",
            b"conflicted\n",
            "conflicted commit\n",
        );
        let mut env = KineticEnvelope::new_draft(&commit_oid, ChangeUid::generate());
        env.conflict_ref = Some("synthetic-conflict-manifest".into());

        let req = PushOntoRequest {
            target_ref: "main".into(),
            old_base_oid: Some(base_oid.to_hex()),
            commit_oids: vec![commit_oid.to_hex()],
            pack_b64,
            envelopes: vec![env],
            actor: Some("agent".into()),
            allow_conflicts: false,
        };

        let (status, res) = execute_push_onto(&common_dir, &req);
        assert_eq!(status, 409, "expected 409 from push_fence_check: {res:?}");
        assert_eq!(res.status, "conflict");
        assert_eq!(res.target_ref, "refs/heads/main");
        assert_eq!(
            res.previous_tip.as_deref(),
            Some(base_oid.to_hex().as_str())
        );
    }

    /// Store a commit with these files.
    fn put_commit(repo: &mut Repository, parents: Vec<Oid>, files: &[(&str, &str)]) -> Oid {
        let format = repo.object_format();
        let mut put = |kind, payload: Vec<u8>| {
            let object = RawObject::new(kind, payload);
            repo.store_mut().put(format, &object).unwrap()
        };
        let entries = files
            .iter()
            .map(|(name, text)| TreeEntry {
                mode: TreeMode::File,
                name: name.to_string(),
                oid: put(ObjectKind::Blob, text.as_bytes().to_vec()),
            })
            .collect();
        let tree = put(ObjectKind::Tree, Tree { entries }.encode().unwrap());
        let sig = test_signature(1_700_000_200);
        let commit = Commit {
            tree,
            parents,
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "m\n".into(),
        };
        put(ObjectKind::Commit, commit.encode().unwrap())
    }

    #[test]
    fn a_history_of_its_own_keeps_the_files_of_the_branch() {
        for (files, second, expected) in [
            (vec![("b", "b\n")], false, Some(vec!["b", "base.txt"])),
            (vec![("b", "b\n")], true, Some(vec!["b", "base.txt", "c"])),
            (vec![("base.txt", "base\n")], false, Some(vec!["base.txt"])),
            (vec![("b", "b\n"), ("base.txt", "x\n")], false, None),
        ] {
            let tmp = TempDir::new().unwrap();
            let (mut repo, base) = init_bare_repo(tmp.path());
            let mut stack = vec![put_commit(&mut repo, Vec::new(), &files)];
            if second {
                let files = [files.as_slice(), &[("c", "c\n")]].concat();
                stack.push(put_commit(&mut repo, stack.clone(), &files));
            }
            let req = PushOntoRequest {
                target_ref: "main".into(),
                old_base_oid: None,
                commit_oids: stack.iter().map(Oid::to_hex).collect(),
                pack_b64: String::new(),
                envelopes: Vec::new(),
                actor: None,
                allow_conflicts: false,
            };
            let (status, res) = execute_push_onto(repo.common_dir(), &req);
            let after = Repository::open(tmp.path()).unwrap();
            let tip = after.refs().resolve("refs/heads/main").unwrap();
            let Some(expected) = expected else {
                assert_eq!((status, tip), (409, base), "{res:?}");
                continue;
            };
            assert_eq!(status, 200, "{res:?}");
            let commit = Commit::decode(&after.get_object(&tip).unwrap().payload).unwrap();
            let tree = after.get_object(&commit.tree).unwrap();
            let tree = Tree::decode(&tree.payload, after.oid_kind()).unwrap();
            let names: Vec<_> = tree.entries.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, expected);
        }
    }
}
