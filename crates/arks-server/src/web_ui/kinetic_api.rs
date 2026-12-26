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
use super::auth_api::{
    corrupt_store_json_response, json_response, pusher_from_http, resolve_actor,
};
use super::stacks::StackSubmitRequest;
use super::store::ForgeStore;
use crate::http::{HttpRequest, HttpResponse};
use crate::push_onto::{PushOntoRequest, execute_push_onto_as, normalize_target_ref};
use crate::ref_gate::{GatedRefUpdate, apply_gated_ref_update};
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

/// Bind Kinetic actor identity to the authenticated principal (`SEC-08`).
///
/// When `store.users` is non-empty, the authenticated user is enforced as the actor;
/// explicit `requested` delegation is allowed only for authenticated `admin` principals
/// (or in open local dev mode when `store.users.is_empty()`).
pub(crate) fn resolve_kinetic_actor(
    store: &ForgeStore,
    req: &HttpRequest,
    requested: Option<&str>,
    fallback: &str,
) -> String {
    let cleaned_req = requested.map(str::trim).filter(|s| !s.is_empty());
    if store.users.is_empty() {
        return cleaned_req.unwrap_or(fallback).to_string();
    }
    match resolve_actor(store, req) {
        Some((user, role)) if role == "admin" => cleaned_req.unwrap_or(&user).to_string(),
        Some((user, _)) => user,
        None => fallback.to_string(),
    }
}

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
    #[serde(default)]
    pub dsse_envelope: Option<arks_kinetic::dsse::DsseEnvelope>,
    #[serde(default)]
    pub sign: bool,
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
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(percent_decode(v));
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
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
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
    if let Ok(oid) = Oid::from_hex(name)
        && repo.get_object(&oid).is_ok()
    {
        return Some(oid);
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

fn commit_tree_expr_readonly(
    kstore: Option<&KineticStore>,
    repo: &Repository,
    commit_oid: &Oid,
) -> Result<ConflictExpr<Option<Oid>>, String> {
    if let Some(ks) = kstore {
        return ks
            .commit_tree_expr(repo, commit_oid)
            .map_err(|e| e.to_string());
    }
    let raw = repo.get_object(commit_oid).map_err(|e| e.to_string())?;
    if raw.kind != ObjectKind::Commit {
        return Err("object is not a commit".into());
    }
    let commit = Commit::decode(&raw.payload).map_err(|e| e.to_string())?;
    Ok(ConflictExpr::resolved(Some(commit.tree)))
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

    let kstore = match KineticStore::open_readonly(mut_repo.common_dir()) {
        Ok(k) => k,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };
    let (Ok(b_expr), Ok(o_expr), Ok(t_expr)) = (
        commit_tree_expr_readonly(kstore.as_ref(), &mut_repo, &base_o),
        commit_tree_expr_readonly(kstore.as_ref(), &mut_repo, &ours_o),
        commit_tree_expr_readonly(kstore.as_ref(), &mut_repo, &theirs_o),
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

/// The commit that a headless commit stands on, and its tree: `base_rev`, without one the tip of the target
/// branch, and `HEAD` when that branch is new. `None` is for the first commit of a repository.
/// In any other one a base that is not there is an error: without its files, the new commit
/// would remove them.
fn base_of_commit(
    repo: &Repository,
    parsed: &HeadlessCommitRequest,
) -> Result<Option<(Oid, Oid)>, (u16, &'static str)> {
    // Before the base is looked up: another first commit can land in between.
    let is_new = repo
        .refs()
        .list_refs("refs/")
        .is_ok_and(|refs| refs.iter().all(|(name, _)| name.starts_with("refs/arks/")));
    let given = |text: &Option<String>| {
        let text = text.as_deref().map(str::trim);
        text.filter(|text| !text.is_empty()).map(str::to_string)
    };
    let named = given(&parsed.base_rev);
    let tip = || {
        let target = normalize_target_ref(&given(&parsed.target_ref)?).ok()?;
        repo.refs().resolve(&target).ok()
    };
    let base = match &named {
        Some(rev) => resolve_commit_oid(repo, Some(rev)),
        None => tip().or_else(|| resolve_commit_oid(repo, None)),
    };
    if let Some(oid) = base {
        let object = |oid: &Oid, kind| repo.get_object(oid).ok().filter(|o| o.kind == kind);
        let commit = object(&oid, ObjectKind::Commit);
        let tree = commit.and_then(|commit| Some(Commit::decode(&commit.payload).ok()?.tree));
        let tree = tree.filter(|tree| object(tree, ObjectKind::Tree).is_some());
        return match tree {
            Some(tree) => Ok(Some((oid, tree))),
            None => Err((400, "invalid base commit")),
        };
    }
    let an_id = named.is_some_and(|rev| Oid::from_hex(&rev).is_ok());
    if is_new && !an_id {
        return Ok(None);
    }
    Err((404, "base_rev not found"))
}

/// Handle `POST .../kinetic/commit` — zero-checkout Headless Agent Commit API.
pub fn api_headless_commit(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let fstore = ForgeStore::load_shared(repo.common_dir());
    if fstore.corrupt {
        return corrupt_store_json_response();
    }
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

    let base = match base_of_commit(&mut_repo, &parsed) {
        Ok(base) => base,
        Err((status, error)) => {
            return json_response(status, &serde_json::json!({"ok": false, "error": error}));
        }
    };
    let base_oid = base.map(|(commit, _)| commit);

    let format = mut_repo.object_format();
    let oid_kind = mut_repo.oid_kind();
    let effective_base_tree = match base {
        Some((_, tree)) => tree,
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

    let actor = resolve_kinetic_actor(&fstore, req, parsed.actor.as_deref(), "headless-agent");
    let pusher = pusher_from_http(&fstore, req);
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
            let (status, res) = execute_push_onto_as(mut_repo.common_dir(), &push_req, &pusher);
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
        let trimmed = target_ref.trim();
        let full_ref = if trimmed.starts_with("refs/") {
            trimmed.to_string()
        } else {
            format!("refs/heads/{trimmed}")
        };
        let current_tip = mut_repo.refs().resolve(&full_ref).ok();
        let upd = GatedRefUpdate {
            refname: full_ref,
            old_oid: current_tip,
            new_oid: Some(commit_oid),
            allow_non_ff: false,
            pusher,
            allow_internal_arks_ref: false,
            trigger_ci: true,
        };
        if let Err(rej) = apply_gated_ref_update(&mut mut_repo, &upd) {
            return json_response(
                rej.http_status(),
                &serde_json::json!({"ok": false, "error": rej.message()}),
            );
        }
        return json_response(
            201,
            &serde_json::json!({
                "ok": true,
                "commit_oid": commit_oid.to_hex(),
                "tree_oid": new_tree_oid.to_hex(),
                "change_uid": env.change_uid.to_base32(),
                "target_ref": parsed.target_ref,
                "rebased": false,
            }),
        );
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

fn decode_dsse_statement_metadata(
    env: &arks_kinetic::dsse::DsseEnvelope,
) -> Result<(String, u64), String> {
    const MAX_DSSE_RAW_BYTES: usize = 512 * 1024;
    const MAX_DSSE_B64_BYTES: usize = MAX_DSSE_RAW_BYTES.div_ceil(3) * 4;
    if env.payload.is_empty() || env.payload.len() > MAX_DSSE_B64_BYTES {
        return Err("DSSE payload missing or exceeds size cap".into());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&env.payload)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&env.payload))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&env.payload))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&env.payload))
        .map_err(|e| format!("invalid DSSE payload base64: {e}"))?;
    if decoded.len() > MAX_DSSE_RAW_BYTES {
        return Err("DSSE decoded payload exceeds size cap".into());
    }
    let stmt: serde_json::Value =
        serde_json::from_slice(&decoded).map_err(|e| format!("invalid DSSE payload JSON: {e}"))?;
    let attest_oid = stmt
        .get("predicate")
        .and_then(|p| p.get("buildDefinition"))
        .and_then(|b| b.get("externalParameters"))
        .and_then(|ep| ep.get("attestOid"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "DSSE payload missing externalParameters.attestOid".to_string())?;
    let started_on = stmt
        .get("predicate")
        .and_then(|p| p.get("runDetails"))
        .and_then(|r| r.get("metadata"))
        .and_then(|m| m.get("startedOn"))
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "DSSE payload missing runDetails.metadata.startedOn".to_string())?;
    Ok((attest_oid.to_string(), started_on))
}

fn collect_trusted_attestation_keys(
    repo: &Repository,
    fstore: &ForgeStore,
) -> Vec<ed25519_dalek::VerifyingKey> {
    let mut trusted: Vec<ed25519_dalek::VerifyingKey> = Vec::new();
    let mut push_unique = |vk: ed25519_dalek::VerifyingKey| {
        if !trusted
            .iter()
            .any(|existing| existing.as_bytes() == vk.as_bytes())
        {
            trusted.push(vk);
        }
    };
    for rule in &fstore.branch_rules {
        for raw in &rule.trusted_attestation_keys {
            if let Ok(vk) = arks_kinetic::dsse::parse_ed25519_verifying_key(raw) {
                push_unique(vk);
            }
        }
    }
    let active_pub =
        super::store::active_forge_dir(repo.common_dir()).join("attestation_signing.pub");
    let pub_path = if active_pub.exists() {
        active_pub
    } else {
        super::store::resolve_forge_file_for_read(repo.common_dir(), "attestation_signing.pub")
    };
    if let Ok(pub_raw) = std::fs::read_to_string(&pub_path)
        && let Ok(vk) = arks_kinetic::dsse::parse_ed25519_verifying_key(&pub_raw)
    {
        push_unique(vk);
    }
    trusted
}

/// Handle `POST .../kinetic/attest` — attach an immutable SHA-256-chained `VerificationAttestation`,
/// optionally verified against a caller-supplied DSSE/SLSA envelope or signed server-side using
/// `<active_forge_dir>/attestation_signing.key`.
pub fn api_headless_post_attest(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let fstore = ForgeStore::load_shared(repo.common_dir());
    if fstore.corrupt {
        return corrupt_store_json_response();
    }
    let parsed: HeadlessAttestRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                400,
                &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
            );
        }
    };
    if parsed.dsse_envelope.is_some() && parsed.sign {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "cannot specify both dsse_envelope and sign=true"}),
        );
    }
    let Ok(commit_oid) = Oid::from_hex(parsed.commit_oid.trim()) else {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "invalid commit_oid hex"}),
        );
    };
    let Ok(raw_commit) = repo.get_object(&commit_oid) else {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "commit_oid does not exist in repository ODB"}),
        );
    };
    if raw_commit.kind != ObjectKind::Commit {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "commit_oid does not reference a Commit object"}),
        );
    }
    let Ok(commit) = Commit::decode(&raw_commit.payload) else {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "failed to decode commit object"}),
        );
    };
    let verified_tree_oid = commit.tree.to_hex();
    if let Some(supplied_tree) = parsed
        .tree_oid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !supplied_tree.eq_ignore_ascii_case(&verified_tree_oid)
    {
        return json_response(
            400,
            &serde_json::json!({
                "ok": false,
                "error": format!(
                    "supplied tree_oid `{supplied_tree}` does not match commit tree `{verified_tree_oid}`"
                )
            }),
        );
    }

    let stdout_digest = parsed
        .stdout_digest
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| sha256_hex(parsed.stdout.as_deref().unwrap_or("").as_bytes()));
    let actor = resolve_kinetic_actor(&fstore, req, parsed.actor.as_deref(), "headless-agent");

    if let Some(dsse_env) = parsed.dsse_envelope {
        let (attest_oid, timestamp_ms) = match decode_dsse_statement_metadata(&dsse_env) {
            Ok(meta) => meta,
            Err(msg) => {
                return json_response(400, &serde_json::json!({"ok": false, "error": msg}));
            }
        };
        let trusted = collect_trusted_attestation_keys(repo, &fstore);
        let candidate = arks_kinetic::attest::VerificationAttestation {
            attest_oid,
            change_uid: parsed.change_uid,
            commit_oid: commit_oid.to_hex(),
            tree_oid: verified_tree_oid,
            command: parsed.command,
            exit_code: parsed.exit_code,
            stdout_digest,
            policy_id: parsed.policy_id,
            actor,
            timestamp_ms,
            prev_attest_oid: parsed.prev_attest_oid,
            dsse_envelope: Some(dsse_env),
            log_ref: None,
            confinement: None,
        };
        let verified = match arks_kinetic::dsse::verify_attestation_dsse(&candidate, &trusted) {
            Ok(v) => v,
            Err(e) => {
                return json_response(
                    400,
                    &serde_json::json!({
                        "ok": false,
                        "error": format!("DSSE attestation verification failed: {e}")
                    }),
                );
            }
        };
        let bytes = match serde_json::to_vec(&candidate) {
            Ok(b) => b,
            Err(e) => {
                return json_response(
                    500,
                    &serde_json::json!({"ok": false, "error": e.to_string()}),
                );
            }
        };
        if let Err(e) = arks_kinetic::ensure_kinetic_layout(repo.common_dir()) {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
        if let Err(e) = arks_kinetic::write_content_addressed_sharded(
            &arks_kinetic::attestations_dir(repo.common_dir()),
            &candidate.attest_oid,
            "json",
            &bytes,
        ) {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
        let chain_len = verify_attestation_chain(repo.common_dir(), &candidate.attest_oid)
            .map(|c| c.len())
            .unwrap_or(0);
        return json_response(
            201,
            &serde_json::json!({
                "ok": true,
                "attestation": candidate,
                "signed": true,
                "key_id": verified.key_id,
                "chain_valid": chain_len >= 1,
                "chain_length": chain_len,
            }),
        );
    }

    // Chain automatically onto the latest attestation for this ChangeUid if `prev_attest_oid` unset.
    let prev = parsed.prev_attest_oid.or_else(|| {
        list_attestations(repo.common_dir()).ok().and_then(|list| {
            list.into_iter()
                .rev()
                .find(|a| a.change_uid == parsed.change_uid)
                .map(|a| a.attest_oid)
        })
    });

    let spec = AttestationSpec {
        change_uid: parsed.change_uid,
        commit_oid: commit_oid.to_hex(),
        tree_oid: verified_tree_oid,
        command: parsed.command,
        exit_code: parsed.exit_code,
        stdout_digest,
        policy_id: parsed.policy_id,
        actor,
        prev_attest_oid: prev,
    };

    if parsed.sign {
        if let Err(denied) = super::auth_api::enforce_admin_rbac(&fstore, req) {
            return denied;
        }
        let forge_dir = super::store::active_forge_dir(repo.common_dir());
        let (signing_key, key_id) =
            match super::admin_2fa::load_or_init_ed25519_keypair(&forge_dir, "attestation_signing")
            {
                Ok(pair) => pair,
                Err(e) => {
                    return json_response(
                        500,
                        &serde_json::json!({
                            "ok": false,
                            "error": format!("failed to load attestation signing key: {e}")
                        }),
                    );
                }
            };
        let rec = match arks_kinetic::attest::record_signed_attestation(
            repo.common_dir(),
            spec,
            &signing_key,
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
        return json_response(
            201,
            &serde_json::json!({
                "ok": true,
                "attestation": rec,
                "signed": true,
                "key_id": key_id,
                "chain_valid": chain_len >= 1,
                "chain_length": chain_len,
            }),
        );
    }

    let rec = match record_attestation(repo.common_dir(), spec) {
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
/// Read-only (`INT-S07`): never initializes `.git/arks/kinetic/` on classic repositories.
pub fn api_headless_get_attest(repo: &Repository, query: &str) -> HttpResponse {
    match KineticStore::open_readonly(repo.common_dir()) {
        Ok(None) => {
            return json_response(
                200,
                &serde_json::json!({
                    "ok": true,
                    "kinetic_enabled": false,
                    "attestations": [],
                }),
            );
        }
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
        Ok(Some(_)) => {}
    }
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
            "kinetic_enabled": true,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::auth_api::hash_user_password;
    use crate::web_ui::store::{SessionRecord, UserAccount, now_unix};
    use arks_object::{TreeEntry, TreeMode};

    fn init_repo_with_commit() -> (tempfile::TempDir, Repository, Oid, Oid) {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "demo", "Demo").unwrap();
        let mut repo = Repository::open(&bare).unwrap();
        let fmt = repo.object_format();
        let blob = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, b"hello\n".to_vec()))
            .unwrap();
        let tree = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "hello.txt".into(),
            oid: blob,
        }])
        .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
            )
            .unwrap();
        let sig = Signature {
            name: "tester".into(),
            email: "tester@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: tree_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "init\n".into(),
        };
        let commit_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &commit_oid, None)
            .unwrap();
        (dir, repo, commit_oid, tree_oid)
    }

    #[test]
    fn get_attest_on_classic_repo_is_readonly_and_does_not_create_kinetic_sidecar() {
        let (_dir, repo, _commit_oid, _tree_oid) = init_repo_with_commit();
        let resp = api_headless_get_attest(&repo, "");
        assert_eq!(resp.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["kinetic_enabled"], false);
        assert_eq!(v["attestations"].as_array().unwrap().len(), 0);
        assert!(!arks_kinetic::is_kinetic_enabled(repo.common_dir()));
        assert!(!repo.common_dir().join("arks").join("v2").exists());
    }

    #[test]
    fn post_attest_verifies_commit_oid_and_true_tree_oid() {
        let (_dir, repo, commit_oid, tree_oid) = init_repo_with_commit();

        // Missing commit OID rejected with 400.
        let req_missing = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "aaaabbbbccccdddd",
                "commit_oid": "1111111111111111111111111111111111111111",
                "exit_code": 0,
                "policy_id": "ci"
            }))
            .unwrap(),
        );
        assert_eq!(api_headless_post_attest(&repo, &req_missing).status, 400);

        // Non-commit OID (tree OID) rejected with 400.
        let req_tree_as_commit = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "aaaabbbbccccdddd",
                "commit_oid": tree_oid.to_hex(),
                "exit_code": 0,
                "policy_id": "ci"
            }))
            .unwrap(),
        );
        assert_eq!(
            api_headless_post_attest(&repo, &req_tree_as_commit).status,
            400
        );

        // Mismatching caller-supplied tree_oid rejected with 400.
        let req_bad_tree = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "aaaabbbbccccdddd",
                "commit_oid": commit_oid.to_hex(),
                "tree_oid": "2222222222222222222222222222222222222222",
                "exit_code": 0,
                "policy_id": "ci"
            }))
            .unwrap(),
        );
        assert_eq!(api_headless_post_attest(&repo, &req_bad_tree).status, 400);

        // Valid commit_oid without tree_oid records verified commit.tree.
        let req_ok = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "aaaabbbbccccdddd",
                "commit_oid": commit_oid.to_hex(),
                "exit_code": 0,
                "policy_id": "ci"
            }))
            .unwrap(),
        );
        let resp = api_headless_post_attest(&repo, &req_ok);
        assert_eq!(resp.status, 201);
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["attestation"]["tree_oid"], tree_oid.to_hex());
        assert_eq!(v["attestation"]["commit_oid"], commit_oid.to_hex());
    }

    #[test]
    fn kinetic_actor_binding_blocks_non_admin_spoofing_and_allows_admin_delegation() {
        let mut store = ForgeStore::default();
        store.users.push(UserAccount {
            username: "alice".into(),
            password_hash: hash_user_password("alice", "pw"),
            role: "maintainer".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.users.push(UserAccount {
            username: "root".into(),
            password_hash: hash_user_password("root", "pw"),
            role: "admin".into(),
            ssh_keys: Vec::new(),
            created_at: 1,
            totp_secret_b32: None,
            recovery_codes: Vec::new(),
            external_ids: Vec::new(),
        });
        store.sessions.push(SessionRecord {
            token: "tok_alice".into(),
            username: "alice".into(),
            csrf_token: "c1".into(),
            expires_at: now_unix() + 3600,
            last_seen_at: 0,
        });
        store.sessions.push(SessionRecord {
            token: "tok_root".into(),
            username: "root".into(),
            csrf_token: "c2".into(),
            expires_at: now_unix() + 3600,
            last_seen_at: 0,
        });

        let mut alice_req = HttpRequest::new("POST", "/api/v1/kinetic/commit", "", Vec::new());
        alice_req.cookie = Some("arks_session=tok_alice".into());
        assert_eq!(
            resolve_kinetic_actor(&store, &alice_req, Some("spoofed-bot"), "headless-agent"),
            "alice"
        );

        let mut admin_req = HttpRequest::new("POST", "/api/v1/kinetic/commit", "", Vec::new());
        admin_req.cookie = Some("arks_session=tok_root".into());
        assert_eq!(
            resolve_kinetic_actor(&store, &admin_req, Some("cloud-agent-01"), "headless-agent"),
            "cloud-agent-01"
        );
    }

    #[test]
    fn headless_commit_auto_rebase_false_routes_through_ref_gate_and_blocks_internal_refs() {
        let (_dir, repo, _commit_oid, _tree_oid) = init_repo_with_commit();
        let req = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/commit",
            "",
            serde_json::to_vec(&serde_json::json!({
                "base_rev": "main",
                "target_ref": "refs/arks/keep/pwned",
                "message": "attempt internal ref write",
                "files": [{"path": "x.txt", "content": "x"}],
                "auto_rebase": false
            }))
            .unwrap(),
        );
        let resp = api_headless_commit(&repo, &req);
        assert_eq!(resp.status, 403);
        assert!(repo.refs().resolve("refs/arks/keep/pwned").is_err());
    }

    /// The status of a headless commit of `x.txt`, and the parents and names of the new tip.
    fn headless(
        repo: &Repository,
        base: serde_json::Value,
        target: &str,
        rebase: bool,
    ) -> (u16, Option<(Vec<Oid>, Vec<String>)>) {
        let refname = format!("refs/heads/{target}");
        let before = repo.refs().resolve(&refname).ok();
        let mut body = serde_json::json!({
            "target_ref": target,
            "message": "m",
            "files": [{"path": "x.txt", "content": "x"}],
            "auto_rebase": rebase
        });
        if base != "missing" {
            body["base_rev"] = base;
        }
        let body = serde_json::to_vec(&body).unwrap();
        let req = HttpRequest::new("POST", "/api/v1/kinetic/commit", "", body);
        let status = api_headless_commit(repo, &req).status;
        let repo = Repository::open(repo.common_dir()).unwrap();
        let after = repo.refs().resolve(&refname).ok();
        let tip = after.filter(|_| after != before).map(|tip| {
            let commit = repo.get_object(&tip).unwrap();
            let commit = Commit::decode(&commit.payload).unwrap();
            let tree = repo.get_object(&commit.tree).unwrap();
            let tree = Tree::decode(&tree.payload, repo.oid_kind()).unwrap();
            let names = tree.entries.into_iter().map(|e| e.name).collect();
            (commit.parents, names)
        });
        (status, tip)
    }

    #[test]
    fn a_headless_commit_keeps_the_files_of_its_base() {
        let names = ["hello.txt", "x.txt"].map(String::from).to_vec();
        let null = serde_json::Value::Null;
        for rebase in [false, true] {
            for target in ["main", "new"] {
                for base in [
                    "main".into(),
                    "".into(),
                    " ".into(),
                    null.clone(),
                    "missing".into(),
                ] {
                    let (_dir, repo, main, _) = init_repo_with_commit();
                    let made = headless(&repo, base.clone(), target, rebase);
                    let expected = (201, Some((vec![main], names.clone())));
                    assert_eq!(made, expected, "{base} {target} {rebase}");
                }
                for base in ["nosuch".to_string(), "1".repeat(40)] {
                    let (_dir, repo, _, _) = init_repo_with_commit();
                    let made = headless(&repo, base.as_str().into(), target, rebase);
                    assert_eq!(made, (404, None), "{base} {target} {rebase}");
                }
                // A base that is not a commit.
                let (_dir, repo, _, tree) = init_repo_with_commit();
                let made = headless(&repo, tree.to_hex().into(), target, rebase);
                assert_eq!(made, (400, None), "{target} {rebase}");
            }
        }
    }

    #[test]
    fn a_base_that_cannot_be_read_is_refused() {
        let (_dir, mut repo, main, tree) = init_repo_with_commit();
        let format = repo.object_format();
        let blob = RawObject::new(ObjectKind::Blob, b"b".to_vec());
        let blob = repo.store_mut().put(format, &blob).unwrap();
        let text = String::from_utf8(repo.get_object(&main).unwrap().payload).unwrap();
        // No commit at all, one whose tree is not there, and one whose tree is a file.
        let texts = [
            "tree\n".to_string(),
            text.replace(&tree.to_hex(), &"1".repeat(40)),
            text.replace(&tree.to_hex(), &blob.to_hex()),
        ];
        for text in texts {
            let object = RawObject::new(ObjectKind::Commit, text.clone().into_bytes());
            let base = repo.store_mut().put(format, &object).unwrap();
            for rebase in [false, true] {
                for target in ["main", "new"] {
                    let made = headless(&repo, base.to_hex().into(), target, rebase);
                    assert_eq!(made, (400, None), "{text} {target} {rebase}");
                }
            }
        }
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), main);
    }

    #[test]
    fn two_first_commits_at_the_same_moment_keep_their_files() {
        for base in ["main", "missing"] {
            for _ in 0..8 {
                let dir = tempfile::tempdir().unwrap();
                let bare = super::super::init_bare_repo(dir.path(), "demo", "Demo").unwrap();
                let start = std::sync::Barrier::new(2);
                let make = |name: &str| {
                    let mut body = serde_json::json!({
                        "target_ref": "main",
                        "message": name,
                        "files": [{"path": name, "content": "x"}]
                    });
                    if base != "missing" {
                        body["base_rev"] = base.into();
                    }
                    let body = serde_json::to_vec(&body).unwrap();
                    let req = HttpRequest::new("POST", "/api/v1/kinetic/commit", "", body);
                    let repo = Repository::open(&bare).unwrap();
                    start.wait();
                    api_headless_commit(&repo, &req).status
                };
                let made = std::thread::scope(|scope| {
                    let other = scope.spawn(|| make("a"));
                    [make("b"), other.join().unwrap()]
                });
                assert_eq!(made, [201, 201], "{base}");
                let repo = Repository::open(&bare).unwrap();
                let tip = repo.refs().resolve("refs/heads/main").unwrap();
                let tip = Commit::decode(&repo.get_object(&tip).unwrap().payload).unwrap();
                let tree = repo.get_object(&tip.tree).unwrap();
                let tree = Tree::decode(&tree.payload, repo.oid_kind()).unwrap();
                let names: Vec<_> = tree.entries.iter().map(|e| e.name.as_str()).collect();
                assert_eq!(names, ["a", "b"], "{base}");
            }
        }
    }

    #[test]
    fn a_headless_commit_needs_a_base_unless_the_repository_is_new() {
        let first = Some((Vec::new(), vec!["x.txt".to_string()]));
        for rebase in [false, true] {
            for base in ["main", "HEAD", "", "missing"] {
                let dir = tempfile::tempdir().unwrap();
                let bare = super::super::init_bare_repo(dir.path(), "demo", "Demo").unwrap();
                let repo = Repository::open(&bare).unwrap();
                let made = headless(&repo, base.into(), "main", rebase);
                assert_eq!(made, (201, first.clone()), "{base} {rebase}");

                // `HEAD` names a branch that is not there, beside one that is.
                let (_dir, repo, main, _) = init_repo_with_commit();
                std::fs::write(repo.common_dir().join("HEAD"), "ref: refs/heads/none\n").unwrap();
                let (status, tip) = headless(&repo, base.into(), "new", rebase);
                if base == "main" {
                    assert_eq!((status, tip.unwrap().0), (201, vec![main]), "{rebase}");
                } else {
                    assert_eq!((status, tip), (404, None), "{base} {rebase}");
                }
            }
        }
    }

    #[test]
    fn post_attest_supports_server_dsse_signing_and_fails_closed_on_tampered_dsse() {
        let (_dir, repo, commit_oid, tree_oid) = init_repo_with_commit();

        // 1. Server-side signing (`sign: true`) persists 0600 keypair and emits valid DSSE envelope.
        let req_sign = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "aaaabbbbccccdddd",
                "commit_oid": commit_oid.to_hex(),
                "command": ["cargo", "test"],
                "exit_code": 0,
                "stdout": "all green",
                "policy_id": "g69-ci",
                "sign": true
            }))
            .unwrap(),
        );
        let resp_sign = api_headless_post_attest(&repo, &req_sign);
        assert_eq!(resp_sign.status, 201);
        let v_sign: serde_json::Value = serde_json::from_slice(&resp_sign.body).unwrap();
        assert_eq!(v_sign["signed"], true);
        let key_id = v_sign["key_id"].as_str().unwrap();
        assert_eq!(key_id.len(), 16);
        assert_eq!(
            v_sign["attestation"]["dsse_envelope"]["signatures"][0]["keyid"],
            key_id
        );
        let fdir = super::super::store::active_forge_dir(repo.common_dir());
        let key_path = fdir.join("attestation_signing.key");
        let pub_path = fdir.join("attestation_signing.pub");
        assert!(key_path.is_file());
        assert!(pub_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(crate::ref_gate::has_valid_signed_dsse_attestation(
            &repo,
            &commit_oid,
            &[]
        ));

        // 2. External trusted-key DSSE envelope verified fail-closed and persisted.
        let ext_sk = ed25519_dalek::SigningKey::from_bytes(&[0x77u8; 32]);
        let ext_vk_hex: String = ext_sk
            .verifying_key()
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        ForgeStore::update(repo.common_dir(), |s| {
            s.branch_rules.push(super::super::store::BranchRule {
                pattern: "main".into(),
                require_pr: false,
                block_force_push: false,
                block_delete: false,
                required_reviews: 0,
                require_attestation: false,
                require_signed_attestation: true,
                trusted_attestation_keys: vec![ext_vk_hex],
            });
        })
        .unwrap();

        let ext_tmp = tempfile::tempdir().unwrap();
        let stdout_digest = sha256_hex(b"ext-ci-pass");
        let ext_signed = arks_kinetic::attest::record_signed_attestation(
            ext_tmp.path(),
            AttestationSpec {
                change_uid: "1111222233334444".into(),
                commit_oid: commit_oid.to_hex(),
                tree_oid: tree_oid.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: stdout_digest.clone(),
                policy_id: "g69-ext".into(),
                actor: "ext-ci".into(),
                prev_attest_oid: None,
            },
            &ext_sk,
        )
        .unwrap();
        let valid_env = ext_signed.dsse_envelope.clone().unwrap();

        // Both dsse_envelope and sign=true rejected with 400.
        let req_both = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "1111222233334444",
                "commit_oid": commit_oid.to_hex(),
                "command": ["cargo", "test"],
                "exit_code": 0,
                "stdout_digest": stdout_digest,
                "policy_id": "g69-ext",
                "actor": "ext-ci",
                "sign": true,
                "dsse_envelope": valid_env,
            }))
            .unwrap(),
        );
        assert_eq!(api_headless_post_attest(&repo, &req_both).status, 400);

        // Valid trusted DSSE envelope accepted with 201.
        let req_ext_ok = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "1111222233334444",
                "commit_oid": commit_oid.to_hex(),
                "command": ["cargo", "test"],
                "exit_code": 0,
                "stdout_digest": stdout_digest,
                "policy_id": "g69-ext",
                "actor": "ext-ci",
                "dsse_envelope": valid_env,
            }))
            .unwrap(),
        );
        let resp_ext = api_headless_post_attest(&repo, &req_ext_ok);
        assert_eq!(resp_ext.status, 201);
        let v_ext: serde_json::Value = serde_json::from_slice(&resp_ext.body).unwrap();
        assert_eq!(v_ext["signed"], true);
        assert_eq!(
            v_ext["key_id"],
            arks_kinetic::dsse::ed25519_key_id(&ext_sk.verifying_key())
        );

        // Tampered DSSE signature rejected with 400.
        let mut tampered_env = valid_env.clone();
        let mut sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(&tampered_env.signatures[0].sig)
            .unwrap();
        sig_bytes[0] ^= 0xff;
        tampered_env.signatures[0].sig =
            base64::engine::general_purpose::STANDARD.encode(&sig_bytes);
        let req_tampered = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "1111222233334444",
                "commit_oid": commit_oid.to_hex(),
                "command": ["cargo", "test"],
                "exit_code": 0,
                "stdout_digest": stdout_digest,
                "policy_id": "g69-ext",
                "actor": "ext-ci",
                "dsse_envelope": tampered_env,
            }))
            .unwrap(),
        );
        assert_eq!(api_headless_post_attest(&repo, &req_tampered).status, 400);

        // Untrusted key DSSE envelope rejected with 400.
        let untrusted_sk = ed25519_dalek::SigningKey::from_bytes(&[0x88u8; 32]);
        let untrusted_signed = arks_kinetic::attest::record_signed_attestation(
            ext_tmp.path(),
            AttestationSpec {
                change_uid: "5555666677778888".into(),
                commit_oid: commit_oid.to_hex(),
                tree_oid: tree_oid.to_hex(),
                command: vec!["cargo".into(), "test".into()],
                exit_code: 0,
                stdout_digest: stdout_digest.clone(),
                policy_id: "g69-ext".into(),
                actor: "ext-ci".into(),
                prev_attest_oid: None,
            },
            &untrusted_sk,
        )
        .unwrap();
        let req_untrusted = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "5555666677778888",
                "commit_oid": commit_oid.to_hex(),
                "command": ["cargo", "test"],
                "exit_code": 0,
                "stdout_digest": stdout_digest,
                "policy_id": "g69-ext",
                "actor": "ext-ci",
                "dsse_envelope": untrusted_signed.dsse_envelope.unwrap(),
            }))
            .unwrap(),
        );
        assert_eq!(api_headless_post_attest(&repo, &req_untrusted).status, 400);

        // Non-admin caller cannot request server-side DSSE signing once users exist.
        ForgeStore::update(repo.common_dir(), |s| {
            s.users.push(crate::web_ui::store::UserAccount {
                username: "bob".into(),
                password_hash: String::new(),
                role: "maintainer".into(),
                ssh_keys: vec![],
                created_at: 1_760_000_000,
                totp_secret_b32: None,
                recovery_codes: vec![],
                external_ids: vec![],
            });
        })
        .unwrap();
        let req_non_admin_sign = HttpRequest::new(
            "POST",
            "/api/v1/kinetic/attest",
            "",
            serde_json::to_vec(&serde_json::json!({
                "change_uid": "9999aaaabbbbcccc",
                "commit_oid": commit_oid.to_hex(),
                "command": ["cargo", "test"],
                "exit_code": 0,
                "stdout": "forged",
                "policy_id": "g69-ci",
                "sign": true,
            }))
            .unwrap(),
        );
        let non_admin_status = api_headless_post_attest(&repo, &req_non_admin_sign).status;
        assert!(matches!(non_admin_status, 401 | 403));
    }
}
