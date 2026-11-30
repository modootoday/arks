//! Open-Source Commit Fabric Receiver & Zero-Loss Draft Recovery (`arks serve`).
//!
//! Mirrors local draft revisions and `KineticEnvelope` records under hidden
//! actor-scoped refs (`refs/arks/fabric/<actor>/<change_uid>`) without polluting
//! public branches (`refs/heads/*`). Supports crash recovery (`arks fabric recover <uid>`)
//! by building an undeltified Git packfile closure + `KineticEnvelope` on demand.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.3.

use crate::push_policy::Pusher;
use crate::ref_gate::{GatedRefUpdate, acquire_repo_ref_lock, apply_gated_ref_update_locked};
use crate::walk::collect_closure;
use arks_kinetic::{KineticEnvelope, KineticStore};
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_pack::{DecodedPack, EncodedPack};
use arks_repo::Repository;
use arks_store::ObjectStore;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Hidden ref namespace for Commit Fabric draft snapshots.
pub const FABRIC_REF_PREFIX: &str = "refs/arks/fabric/";

/// One mirrored draft head pointer in a Commit Fabric sync request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricHeadEntry {
    pub change_uid: String,
    pub commit_oid: String,
}

/// Request payload for `POST /api/v1/kinetic/fabric/sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricSyncRequest {
    pub actor: String,
    #[serde(default)]
    pub pack_b64: String,
    #[serde(default)]
    pub envelopes: Vec<KineticEnvelope>,
    pub heads: Vec<FabricHeadEntry>,
}

/// Response payload for `POST /api/v1/kinetic/fabric/sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricSyncResponse {
    pub ok: bool,
    pub synced_changes: usize,
    pub refs: Vec<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// One fabric draft summary returned by `GET /api/v1/kinetic/fabric/list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricDraftSummary {
    pub actor: String,
    pub change_uid: String,
    pub commit_oid: String,
    pub ref_name: String,
    pub subject: String,
}

/// Recovery payload returned by `GET /api/v1/kinetic/fabric/recover/<change_uid>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricRecoverResponse {
    pub ok: bool,
    pub actor: String,
    pub change_uid: String,
    pub commit_oid: String,
    pub envelope: Option<KineticEnvelope>,
    pub pack_b64: String,
    #[serde(default)]
    pub message: Option<String>,
}

/// Sanitize an actor or ChangeUid path component for safe Git ref naming.
pub fn sanitize_fabric_component(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 80
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!("invalid fabric identifier `{trimmed}`"));
    }
    Ok(trimmed.to_string())
}

/// Ingest mirrored drafts into the server ODB, persist `KineticEnvelope`s, and update
/// `refs/arks/fabric/<actor>/<change_uid>` pointers as a local pusher.
pub fn handle_fabric_sync(git_dir: &Path, req: &FabricSyncRequest) -> (u16, FabricSyncResponse) {
    handle_fabric_sync_as(git_dir, req, &Pusher::local())
}

/// Ingest mirrored drafts with an explicit authenticated [`Pusher`] identity routed
/// through [`crate::ref_gate`].
pub fn handle_fabric_sync_as(
    git_dir: &Path,
    req: &FabricSyncRequest,
    pusher: &Pusher,
) -> (u16, FabricSyncResponse) {
    let actor = match sanitize_fabric_component(&req.actor) {
        Ok(a) => a,
        Err(msg) => {
            return (
                400,
                FabricSyncResponse {
                    ok: false,
                    synced_changes: 0,
                    refs: Vec::new(),
                    message: Some(msg),
                },
            );
        }
    };

    let Ok(mut repo) = Repository::open(git_dir) else {
        return (
            500,
            FabricSyncResponse {
                ok: false,
                synced_changes: 0,
                refs: Vec::new(),
                message: Some("repository unavailable".into()),
            },
        );
    };

    let guard = match acquire_repo_ref_lock(repo.common_dir()) {
        Ok(g) => g,
        Err(msg) => {
            return (
                500,
                FabricSyncResponse {
                    ok: false,
                    synced_changes: 0,
                    refs: Vec::new(),
                    message: Some(msg),
                },
            );
        }
    };
    if let Ok(fresh) = Repository::open(git_dir) {
        repo = fresh;
    }
    let fstore = crate::web_ui::store::ForgeStore::load_shared(repo.common_dir());
    if fstore.corrupt {
        return (
            500,
            FabricSyncResponse {
                ok: false,
                synced_changes: 0,
                refs: Vec::new(),
                message: Some("forge store is corrupted (fail-closed)".into()),
            },
        );
    }
    if fstore.archived {
        return (
            403,
            FabricSyncResponse {
                ok: false,
                synced_changes: 0,
                refs: Vec::new(),
                message: Some("repository is archived (read-only)".into()),
            },
        );
    }

    if !req.pack_b64.trim().is_empty() {
        let pack_bytes = match base64::engine::general_purpose::STANDARD.decode(req.pack_b64.trim())
        {
            Ok(b) => b,
            Err(e) => {
                return (
                    400,
                    FabricSyncResponse {
                        ok: false,
                        synced_changes: 0,
                        refs: Vec::new(),
                        message: Some(format!("invalid pack_b64: {e}")),
                    },
                );
            }
        };
        if !pack_bytes.starts_with(b"PACK") {
            return (
                400,
                FabricSyncResponse {
                    ok: false,
                    synced_changes: 0,
                    refs: Vec::new(),
                    message: Some("pack_b64 missing PACK header".into()),
                },
            );
        }
        let format = repo.object_format();
        let decoded = match DecodedPack::decode(&pack_bytes, format) {
            Ok(d) => d,
            Err(e) => {
                return (
                    400,
                    FabricSyncResponse {
                        ok: false,
                        synced_changes: 0,
                        refs: Vec::new(),
                        message: Some(format!("pack decode failed: {e}")),
                    },
                );
            }
        };
        for obj in decoded.objects {
            if let Err(e) = repo.store_mut().put(format, &obj.object) {
                return (
                    500,
                    FabricSyncResponse {
                        ok: false,
                        synced_changes: 0,
                        refs: Vec::new(),
                        message: Some(format!("object ingest failed: {e}")),
                    },
                );
            }
        }
    }

    let kstore = match KineticStore::open(repo.common_dir()) {
        Ok(k) => k,
        Err(e) => {
            return (
                500,
                FabricSyncResponse {
                    ok: false,
                    synced_changes: 0,
                    refs: Vec::new(),
                    message: Some(format!("kstore open: {e}")),
                },
            );
        }
    };

    for env in &req.envelopes {
        if let Err(e) = kstore.put_envelope(env) {
            return (
                500,
                FabricSyncResponse {
                    ok: false,
                    synced_changes: 0,
                    refs: Vec::new(),
                    message: Some(format!("envelope store failed: {e}")),
                },
            );
        }
    }

    let mut written_refs = Vec::with_capacity(req.heads.len());
    for head in &req.heads {
        let uid = match sanitize_fabric_component(&head.change_uid.to_ascii_lowercase()) {
            Ok(u) => u,
            Err(msg) => {
                return (
                    400,
                    FabricSyncResponse {
                        ok: false,
                        synced_changes: written_refs.len(),
                        refs: written_refs,
                        message: Some(msg),
                    },
                );
            }
        };
        let oid = match Oid::from_hex(head.commit_oid.trim()) {
            Ok(o) => o,
            Err(e) => {
                return (
                    400,
                    FabricSyncResponse {
                        ok: false,
                        synced_changes: written_refs.len(),
                        refs: written_refs,
                        message: Some(format!("invalid commit_oid `{}`: {e}", head.commit_oid)),
                    },
                );
            }
        };
        if repo.get_object(&oid).is_err() {
            return (
                400,
                FabricSyncResponse {
                    ok: false,
                    synced_changes: written_refs.len(),
                    refs: written_refs,
                    message: Some(format!(
                        "commit `{}` not present in pack or server ODB",
                        oid.to_hex()
                    )),
                },
            );
        }
        let ref_name = format!("{FABRIC_REF_PREFIX}{actor}/{uid}");
        let gate_upd = GatedRefUpdate {
            refname: ref_name.clone(),
            old_oid: None,
            new_oid: Some(oid),
            allow_non_ff: true,
            pusher: pusher.clone(),
            allow_internal_arks_ref: true,
            trigger_ci: false,
        };
        if let Err(rej) = apply_gated_ref_update_locked(&mut repo, &gate_upd, &guard) {
            return (
                rej.http_status(),
                FabricSyncResponse {
                    ok: false,
                    synced_changes: written_refs.len(),
                    refs: written_refs,
                    message: Some(format!("fabric ref update `{ref_name}` failed: {rej}")),
                },
            );
        }
        written_refs.push(ref_name);
    }

    (
        200,
        FabricSyncResponse {
            ok: true,
            synced_changes: written_refs.len(),
            refs: written_refs,
            message: None,
        },
    )
}

/// List Commit Fabric drafts stored on the server (optionally filtered by `actor`).
///
/// Strictly read-only (OD-1): uses `KineticStore::open_readonly` if present and never
/// initializes `.git/arks/kinetic/` on classic repositories.
pub fn list_fabric_drafts(
    repo: &Repository,
    actor_filter: Option<&str>,
) -> Vec<FabricDraftSummary> {
    let prefix = match actor_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => format!("{FABRIC_REF_PREFIX}{a}/"),
        None => FABRIC_REF_PREFIX.to_string(),
    };
    let _kstore_ro = KineticStore::open_readonly(repo.common_dir())
        .ok()
        .flatten();
    let refs = repo.refs().list_refs(&prefix).unwrap_or_default();
    let mut out = Vec::with_capacity(refs.len());
    for (rname, oid) in refs {
        let Some(rest) = rname.strip_prefix(FABRIC_REF_PREFIX) else {
            continue;
        };
        let Some((actor, uid)) = rest.split_once('/') else {
            continue;
        };
        let subject = repo
            .get_object(&oid)
            .ok()
            .filter(|o| o.kind == ObjectKind::Commit)
            .and_then(|o| Commit::decode(&o.payload).ok())
            .map(|c| c.message.lines().next().unwrap_or("").trim().to_string())
            .unwrap_or_default();
        out.push(FabricDraftSummary {
            actor: actor.to_string(),
            change_uid: uid.to_string(),
            commit_oid: oid.to_hex(),
            ref_name: rname,
            subject,
        });
    }
    out.sort_by(|a, b| {
        a.actor
            .cmp(&b.actor)
            .then_with(|| a.change_uid.cmp(&b.change_uid))
    });
    out
}

/// Recover a mirrored draft by `ChangeUid` (or unambiguous prefix) as a self-contained packfile.
pub fn handle_fabric_recover(
    git_dir: &Path,
    change_uid_prefix: &str,
    actor_filter: Option<&str>,
) -> (u16, FabricRecoverResponse) {
    let norm = change_uid_prefix
        .trim()
        .strip_prefix("k-")
        .unwrap_or(change_uid_prefix.trim())
        .to_ascii_lowercase();
    if norm.is_empty() {
        return (400, recover_err("change_uid prefix cannot be empty"));
    }

    let Ok(repo) = Repository::open(git_dir) else {
        return (500, recover_err("repository unavailable"));
    };

    let drafts = list_fabric_drafts(&repo, actor_filter);
    let matches: Vec<FabricDraftSummary> = drafts
        .into_iter()
        .filter(|d| d.change_uid.starts_with(&norm))
        .collect();

    if matches.is_empty() {
        return (
            404,
            recover_err(format!(
                "no Commit Fabric draft matches `{change_uid_prefix}`"
            )),
        );
    }
    let chosen = if matches.len() == 1 {
        matches[0].clone()
    } else {
        let exact: Vec<FabricDraftSummary> = matches
            .iter()
            .filter(|d| d.change_uid == norm)
            .cloned()
            .collect();
        if exact.len() == 1 {
            exact[0].clone()
        } else {
            return (
                409,
                recover_err(format!(
                    "ambiguous Commit Fabric ChangeUid `{change_uid_prefix}` ({} matches)",
                    matches.len()
                )),
            );
        }
    };
    let oid = match Oid::from_hex(&chosen.commit_oid) {
        Ok(o) => o,
        Err(e) => return (500, recover_err(format!("corrupt fabric ref oid: {e}"))),
    };

    let get = |o: &Oid| match repo.store().get(o) {
        Ok(obj) => Ok(Some(obj)),
        Err(arks_store::StoreError::NotFound(_)) => Ok(None),
        Err(e) => Err(crate::error::ServerError::Msg(e.to_string())),
    };
    let objects = match collect_closure(&[oid], get) {
        Ok(objs) => objs,
        Err(e) => return (500, recover_err(format!("closure walk failed: {e}"))),
    };
    let pack = match EncodedPack::from_undeltified(repo.object_format(), &objects) {
        Ok(p) => p,
        Err(e) => return (500, recover_err(format!("pack encode failed: {e}"))),
    };
    let pack_b64 = base64::engine::general_purpose::STANDARD.encode(&pack.pack);

    // OD-1 read-only safety: never initialize `.git/arks/kinetic/` on read-only recover queries.
    let envelope = KineticStore::open_readonly(repo.common_dir())
        .ok()
        .flatten()
        .and_then(|k| k.get_or_synth_envelope(&repo, &oid).ok());

    (
        200,
        FabricRecoverResponse {
            ok: true,
            actor: chosen.actor.clone(),
            change_uid: chosen.change_uid.clone(),
            commit_oid: chosen.commit_oid.clone(),
            envelope,
            pack_b64,
            message: None,
        },
    )
}

fn recover_err(msg: impl Into<String>) -> FabricRecoverResponse {
    FabricRecoverResponse {
        ok: false,
        actor: String::new(),
        change_uid: String::new(),
        commit_oid: String::new(),
        envelope: None,
        pack_b64: String::new(),
        message: Some(msg.into()),
    }
}
