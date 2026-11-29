//! `K-Agent` Headless Server Commit API (`/api/v1/kinetic/{tree,blob,patch,merge-check,commit,attest,stack}`
//! and `/api/v1/repos/{owner}/{repo}/kinetic/*`).
//!
//! Enables stateless cloud coding agents with **zero local checkout** to inspect trees/blobs,
//! stage patches, run algebraic `K-Merge` conflict checks, create attested commits with
//! structured `ProvenanceHeader`s, and land atomically via `push --onto` over HTTPS with
//! RBAC, private-401, archived-403, and CSRF protection inherited from `handle_kinetic_api`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §9.3.

use super::RepoContext;
use super::auth_api::json_response;
use super::stacks::StackSubmitRequest;
use crate::http::{HttpRequest, HttpResponse};
use crate::push_onto::{PushOntoRequest, execute_push_onto};
use arks_kinetic::{
    ActorKind, AttestationSpec, ChangeUid, ConflictExpr, InMemoryWorkspace, KineticCommitSpec,
    KineticStore, OverlayEdit, ProvenanceHeader, ResolverRegistry, SameChangePolicy, Visibility,
    apply_overlay_to_tree, atomic::sha256_hex, list_attestations, lookup_tree_path,
    merge_trees_algebraic, record_attestation, verify_attestation_chain,
};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore as _;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
pub struct HeadlessFileEdit {
    pub path: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub content_b64: Option<String>,
    #[serde(default)]
    pub delete: bool,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HeadlessPatchRequest {
    #[serde(default)]
    pub base_rev: Option<String>,
    pub files: Vec<HeadlessFileEdit>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HeadlessMergeCheckRequest {
    pub base_rev: String,
    pub ours_rev: String,
    pub theirs_rev: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HeadlessCommitRequest {
    #[serde(default)]
    pub base_rev: Option<String>,
    #[serde(default)]
    pub target_ref: Option<String>,
    pub message: String,
    pub files: Vec<HeadlessFileEdit>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub change_uid: Option<String>,
    #[serde(default)]
    pub intent: Option<String>,
    #[serde(default)]
    pub task_ref: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default = "default_true")]
    pub auto_rebase: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct HeadlessAttestRequest {
    pub change_uid: String,
    pub commit_oid: String,
    #[serde(default)]
    pub tree_oid: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
    pub exit_code: i32,
    #[serde(default)]
    pub stdout: Option<String>,
    #[serde(default)]
    pub stdout_digest: Option<String>,
    pub policy_id: String,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub prev_attest_oid: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct TreeEntryDto {
    name: String,
    mode: String,
    kind: String,
    oid: String,
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(percent_decode(v));
            }
        }
    }
    None
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let mut out = Vec::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve_commit_oid(repo: &Repository, rev: Option<&str>) -> Option<Oid> {
    let name = rev
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD");
    if let Ok(oid) = Oid::from_hex(name) {
        if repo.get_object(&oid).is_ok() {
            return Some(oid);
        }
    }
    for cand in [
        name.to_string(),
        format!("refs/heads/{name}"),
        format!("refs/tags/{name}"),
    ] {
        if let Ok(oid) = repo.refs().resolve(&cand) {
            return Some(oid);
        }
    }
    None
}

fn build_overlay(files: &[HeadlessFileEdit]) -> Result<BTreeMap<String, OverlayEdit>, String> {
    let mut overlay = BTreeMap::new();
    for f in files {
        let norm = InMemoryWorkspace::normalize_path(&f.path).map_err(|e| e.to_string())?;
        if f.delete {
            overlay.insert(norm, OverlayEdit::Delete);
        } else {
            let bytes = if let Some(ref b64) = f.content_b64 {
                base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .map_err(|e| format!("invalid content_b64 for `{norm}`: {e}"))?
            } else {
                f.content.as_deref().unwrap_or("").as_bytes().to_vec()
            };
            let mode = f
                .mode
                .clone()
                .filter(|m| matches!(m.as_str(), "100644" | "100755" | "120000"))
                .unwrap_or_else(|| "100644".to_string());
            overlay.insert(norm, OverlayEdit::Put { mode, bytes });
        }
    }
    Ok(overlay)
}

/// Handle `GET .../kinetic/tree?rev=<rev>&path=<subpath>`.
pub fn api_headless_tree(repo: &Repository, query: &str) -> HttpResponse {
    let rev_q = query_param(query, "rev");
    let subpath = query_param(query, "path").unwrap_or_default();
    let Some(commit_oid) = resolve_commit_oid(repo, rev_q.as_deref()) else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": "revision not found"}),
        );
    };
    let Ok(commit_raw) = repo.get_object(&commit_oid) else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": "commit missing"}),
        );
    };
    let Ok(commit) = Commit::decode(&commit_raw.payload) else {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "not a commit"}),
        );
    };

    let target_tree_oid = if subpath.trim().is_empty() {
        commit.tree
    } else {
        let norm = match InMemoryWorkspace::normalize_path(&subpath) {
            Ok(n) => n,
            Err(e) => {
                return json_response(
                    400,
                    &serde_json::json!({"ok": false, "error": e.to_string()}),
                );
            }
        };
        match lookup_tree_path(repo, repo.oid_kind(), commit.tree, &norm) {
            Ok(Some((mode, oid))) if mode.is_tree() => oid,
            Ok(Some(_)) => {
                return json_response(
                    400,
                    &serde_json::json!({"ok": false, "error": format!("path `{norm}` is a blob, not a tree")}),
                );
            }
            _ => {
                return json_response(
                    404,
                    &serde_json::json!({"ok": false, "error": format!("tree path `{norm}` not found")}),
                );
            }
        }
    };

    let Ok(tree_raw) = repo.get_object(&target_tree_oid) else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": "tree missing"}),
        );
    };
    let Ok(tree) = Tree::decode(&tree_raw.payload, repo.oid_kind()) else {
        return json_response(
            500,
            &serde_json::json!({"ok": false, "error": "corrupt tree"}),
        );
    };

    let entries: Vec<TreeEntryDto> = tree
        .entries
        .into_iter()
        .map(|e| TreeEntryDto {
            kind: if e.mode.is_tree() {
                "tree".into()
            } else {
                "blob".into()
            },
            mode: e.mode.as_str().to_string(),
            name: e.name,
            oid: e.oid.to_hex(),
        })
        .collect();

    json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "commit_oid": commit_oid.to_hex(),
            "tree_oid": target_tree_oid.to_hex(),
            "path": subpath,
            "entries": entries,
        }),
    )
}

/// Handle `GET .../kinetic/blob?rev=<rev>&path=<file>`.
pub fn api_headless_blob(repo: &Repository, query: &str) -> HttpResponse {
    let rev_q = query_param(query, "rev");
    let Some(path) = query_param(query, "path") else {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "`path` query parameter is required"}),
        );
    };
    let norm = match InMemoryWorkspace::normalize_path(&path) {
        Ok(n) => n,
        Err(e) => {
            return json_response(
                400,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };
    let Some(commit_oid) = resolve_commit_oid(repo, rev_q.as_deref()) else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": "revision not found"}),
        );
    };
    let Ok(commit) = repo
        .get_object(&commit_oid)
        .ok()
        .and_then(|r| Commit::decode(&r.payload).ok())
        .ok_or(())
    else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": "commit missing"}),
        );
    };

    match lookup_tree_path(repo, repo.oid_kind(), commit.tree, &norm) {
        Ok(Some((mode, blob_oid))) if !mode.is_tree() => {
            let Ok(blob) = repo.get_object(&blob_oid) else {
                return json_response(
                    404,
                    &serde_json::json!({"ok": false, "error": "blob missing"}),
                );
            };
            let content_utf8 = String::from_utf8(blob.payload.clone()).ok();
            let content_b64 = base64::engine::general_purpose::STANDARD.encode(&blob.payload);
            json_response(
                200,
                &serde_json::json!({
                    "ok": true,
                    "commit_oid": commit_oid.to_hex(),
                    "path": norm,
                    "mode": mode.as_str(),
                    "oid": blob_oid.to_hex(),
                    "size": blob.payload.len(),
                    "content": content_utf8,
                    "content_b64": content_b64,
                }),
            )
        }
        _ => json_response(
            404,
            &serde_json::json!({"ok": false, "error": format!("blob `{norm}` not found")}),
        ),
    }
}

/// Handle `POST .../kinetic/patch` — structural-sharing tree patch in memory without ref update.
pub fn api_headless_patch(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let parsed: HeadlessPatchRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                400,
                &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
            );
        }
    };
    let overlay = match build_overlay(&parsed.files) {
        Ok(o) => o,
        Err(msg) => return json_response(400, &serde_json::json!({"ok": false, "error": msg})),
    };
    let Ok(mut mut_repo) = Repository::open(repo.common_dir()) else {
        return json_response(
            500,
            &serde_json::json!({"ok": false, "error": "repo open failed"}),
        );
    };
    let Some(base_oid) = resolve_commit_oid(&mut_repo, parsed.base_rev.as_deref()) else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": "base_rev not found"}),
        );
    };
    let Ok(base_commit) = mut_repo
        .get_object(&base_oid)
        .ok()
        .and_then(|r| Commit::decode(&r.payload).ok())
        .ok_or(())
    else {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "invalid base commit"}),
        );
    };

    let format = mut_repo.object_format();
    let oid_kind = mut_repo.oid_kind();
    let new_tree_oid =
        match apply_overlay_to_tree(&mut mut_repo, format, oid_kind, base_commit.tree, &overlay) {
            Ok(oid) => oid,
            Err(e) => {
                return json_response(
                    500,
                    &serde_json::json!({"ok": false, "error": e.to_string()}),
                );
            }
        };
    json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "base_commit_oid": base_oid.to_hex(),
            "new_tree_oid": new_tree_oid.to_hex(),
            "changed_count": overlay.len(),
        }),
    )
}

/// Handle `POST .../kinetic/merge-check` — server-side algebraic `K-Merge` conflict probe.
pub fn api_headless_merge_check(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let parsed: HeadlessMergeCheckRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                400,
                &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
            );
        }
    };
    let Ok(mut mut_repo) = Repository::open(repo.common_dir()) else {
        return json_response(
            500,
            &serde_json::json!({"ok": false, "error": "repo open failed"}),
        );
    };
    let (Some(base_o), Some(ours_o), Some(theirs_o)) = (
        resolve_commit_oid(&mut_repo, Some(&parsed.base_rev)),
        resolve_commit_oid(&mut_repo, Some(&parsed.ours_rev)),
        resolve_commit_oid(&mut_repo, Some(&parsed.theirs_rev)),
    ) else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": "one or more revisions not found"}),
        );
    };

    let kstore = match KineticStore::open(mut_repo.common_dir()) {
        Ok(k) => k,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };
    let (Ok(b_expr), Ok(o_expr), Ok(t_expr)) = (
        kstore.commit_tree_expr(&mut_repo, &base_o),
        kstore.commit_tree_expr(&mut_repo, &ours_o),
        kstore.commit_tree_expr(&mut_repo, &theirs_o),
    ) else {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "failed to load commit trees"}),
        );
    };

    let merged_expr = ConflictExpr::merge(&b_expr, &o_expr, &t_expr);
    let format = mut_repo.object_format();
    let resolvers = ResolverRegistry::default();
    let outcome = match merge_trees_algebraic(
        mut_repo.store_mut(),
        format,
        &merged_expr,
        SameChangePolicy::Accept,
        &resolvers,
    ) {
        Ok(o) => o,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    let conflicts = outcome
        .conflict_manifest
        .map(|m| m.paths)
        .unwrap_or_default();
    let has_conflicts = !conflicts.is_empty();
    json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "clean": !has_conflicts,
            "has_conflicts": has_conflicts,
            "merged_tree_oid": outcome.git_tree_oid.to_hex(),
            "conflicts": conflicts,
        }),
    )
}

/// Handle `POST .../kinetic/commit` — zero-checkout Headless Agent Commit API.
pub fn api_headless_commit(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let parsed: HeadlessCommitRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                400,
                &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
            );
        }
    };
    if parsed.message.trim().is_empty() {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "commit message cannot be empty"}),
        );
    }
    let overlay = match build_overlay(&parsed.files) {
        Ok(o) => o,
        Err(msg) => return json_response(400, &serde_json::json!({"ok": false, "error": msg})),
    };

    let Ok(mut mut_repo) = Repository::open(repo.common_dir()) else {
        return json_response(
            500,
            &serde_json::json!({"ok": false, "error": "repo open failed"}),
        );
    };
    let kstore = match KineticStore::open(mut_repo.common_dir()) {
        Ok(k) => k,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    let base_ref_hint = parsed.base_rev.as_deref().or(parsed.target_ref.as_deref());
    let base_oid = resolve_commit_oid(&mut_repo, base_ref_hint);
    let base_tree = base_oid.and_then(|o| {
        mut_repo
            .get_object(&o)
            .ok()
            .and_then(|r| Commit::decode(&r.payload).ok())
            .map(|c| c.tree)
    });

    let format = mut_repo.object_format();
    let oid_kind = mut_repo.oid_kind();
    let effective_base_tree = match base_tree {
        Some(oid) => oid,
        None => match mut_repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Tree, Vec::new()))
        {
            Ok(oid) => oid,
            Err(e) => {
                return json_response(
                    500,
                    &serde_json::json!({"ok": false, "error": e.to_string()}),
                );
            }
        },
    };
    let new_tree_oid = match apply_overlay_to_tree(
        &mut mut_repo,
        format,
        oid_kind,
        effective_base_tree,
        &overlay,
    ) {
        Ok(o) => o,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    let actor = parsed
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("headless-agent")
        .to_string();
    let ts = (arks_kinetic::atomic::now_ms() / 1000) as i64;
    let sig = Signature {
        name: actor.clone(),
        email: format!("{actor}@example.invalid"),
        timestamp: ts,
        timezone: "+0000".to_string(),
    };
    let change_uid = parsed
        .change_uid
        .as_deref()
        .and_then(|s| ChangeUid::parse_base32(s).ok())
        .unwrap_or_else(ChangeUid::generate);

    let provenance = Some(ProvenanceHeader {
        actor_kind: ActorKind::Agent,
        actor_id: actor.clone(),
        session_id: parsed.session_id.or_else(|| Some(actor.clone())),
        task_ref: parsed.task_ref,
        intent_summary: parsed.intent,
        attestation_oids: Vec::new(),
    });

    let msg = if parsed.message.ends_with('\n') {
        parsed.message.clone()
    } else {
        format!("{}\n", parsed.message)
    };
    let (commit_oid, env) = match kstore.create_kinetic_commit(
        &mut mut_repo,
        KineticCommitSpec {
            tree_oid: new_tree_oid,
            parents: base_oid.into_iter().collect(),
            author: sig.clone(),
            committer: sig,
            message: msg,
            change_uid,
            predecessors: Vec::new(),
            conflict_manifest: None,
            provenance,
            visibility: Visibility::Draft,
            emit_change_id_trailer: true,
        },
    ) {
        Ok(res) => res,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    if let Some(ref target_ref) = parsed.target_ref {
        if parsed.auto_rebase {
            let push_req = PushOntoRequest {
                target_ref: target_ref.clone(),
                old_base_oid: base_oid.map(|o| o.to_hex()),
                commit_oids: vec![commit_oid.to_hex()],
                pack_b64: String::new(),
                envelopes: vec![env.clone()],
                actor: Some(actor),
                allow_conflicts: false,
            };
            let (status, res) = execute_push_onto(mut_repo.common_dir(), &push_req);
            if status != 200 {
                return json_response(
                    status,
                    &serde_json::json!({
                        "ok": false,
                        "status": res.status,
                        "error": res.message.unwrap_or_else(|| "headless auto-rebase conflict".into()),
                        "conflicts": res.conflicts,
                    }),
                );
            }
            return json_response(
                201,
                &serde_json::json!({
                    "ok": true,
                    "commit_oid": res.new_tip.unwrap_or_else(|| commit_oid.to_hex()),
                    "tree_oid": new_tree_oid.to_hex(),
                    "change_uid": env.change_uid.to_base32(),
                    "target_ref": res.target_ref,
                    "rebased": res.rebased,
                }),
            );
        }
        let full_ref = if target_ref.starts_with("refs/") {
            target_ref.clone()
        } else {
            format!("refs/heads/{target_ref}")
        };
        if let Err(e) = mut_repo.refs_mut().update(&full_ref, &commit_oid, None) {
            return json_response(
                409,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    }

    let _ = kstore.reconcile_external_git(&mut_repo, "headless-api");
    json_response(
        201,
        &serde_json::json!({
            "ok": true,
            "commit_oid": commit_oid.to_hex(),
            "tree_oid": new_tree_oid.to_hex(),
            "change_uid": env.change_uid.to_base32(),
            "target_ref": parsed.target_ref,
            "rebased": false,
        }),
    )
}

/// Handle `POST .../kinetic/attest` — attach an immutable SHA-256-chained `VerificationAttestation`.
pub fn api_headless_post_attest(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let parsed: HeadlessAttestRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                400,
                &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
            );
        }
    };
    let stdout_digest = parsed
        .stdout_digest
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| sha256_hex(parsed.stdout.as_deref().unwrap_or("").as_bytes()));
    let tree_oid = parsed.tree_oid.unwrap_or_else(|| parsed.commit_oid.clone());
    let actor = parsed
        .actor
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "headless-agent".to_string());

    // Chain automatically onto the latest attestation for this ChangeUid if `prev_attest_oid` unset.
    let prev = parsed.prev_attest_oid.or_else(|| {
        list_attestations(repo.common_dir()).ok().and_then(|list| {
            list.into_iter()
                .rev()
                .find(|a| a.change_uid == parsed.change_uid)
                .map(|a| a.attest_oid)
        })
    });

    let rec = match record_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid: parsed.change_uid,
            commit_oid: parsed.commit_oid,
            tree_oid,
            command: parsed.command,
            exit_code: parsed.exit_code,
            stdout_digest,
            policy_id: parsed.policy_id,
            actor,
            prev_attest_oid: prev,
        },
    ) {
        Ok(r) => r,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    let chain_len = verify_attestation_chain(repo.common_dir(), &rec.attest_oid)
        .map(|c| c.len())
        .unwrap_or(0);
    json_response(
        201,
        &serde_json::json!({
            "ok": true,
            "attestation": rec,
            "chain_valid": chain_len >= 1,
            "chain_length": chain_len,
        }),
    )
}

/// Handle `GET .../kinetic/attest` (optional `?change_uid=<uid>`).
pub fn api_headless_get_attest(repo: &Repository, query: &str) -> HttpResponse {
    let filter_uid = query_param(query, "change_uid");
    let all = list_attestations(repo.common_dir()).unwrap_or_default();
    let filtered: Vec<_> = match filter_uid {
        Some(ref u) => {
            let norm = u
                .trim()
                .strip_prefix("k-")
                .unwrap_or(u.trim())
                .to_ascii_lowercase();
            all.into_iter()
                .filter(|a| a.change_uid.to_ascii_lowercase().starts_with(&norm))
                .collect()
        }
        None => all,
    };
    json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "attestations": filtered,
        }),
    )
}

/// Handle `POST .../kinetic/stack` alias forwarding to native `upsert_stack`.
pub fn api_headless_post_stack(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let parsed: StackSubmitRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                400,
                &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
            );
        }
    };
    super::stacks::upsert_stack(repo, ctx, req, parsed)
}
