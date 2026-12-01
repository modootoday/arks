//! `K-Forge` Kinetic HTTP API (`push --onto`, Commit Fabric, Native Stacked PRs,
//! live PR/CI badges) and strict-CSP `/stacks` SSR Web UI.
//!
//! All write routes enforce RBAC (`enforce_write_rbac`) and archived-repository
//! immutability (`403 Forbidden`); all read routes enforce private-repository visibility.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.2, §8.3.

use super::auth_api::{
    corrupt_store_json_response, enforce_read_visibility, enforce_write_rbac, json_response,
    pusher_from_http,
};
use super::kinetic_api::resolve_kinetic_actor;
use super::store::{ForgeStore, PullRequestRecord, StackItemRecord, StackRecord, now_unix};
use super::{RepoContext, html_escape};
use crate::fabric::{
    FabricSyncRequest, handle_fabric_recover, handle_fabric_sync_as, list_fabric_drafts,
};
use crate::http::{HttpRequest, HttpResponse};
use crate::push_onto::{PushOntoRequest, execute_push_onto_as};
use crate::push_policy::Pusher;
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Input item for `POST /api/v1/kinetic/stacks`.
#[derive(Debug, Clone, Deserialize)]
pub struct StackSubmitItem {
    pub change_uid: String,
    pub commit_oid: String,
    pub branch: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
}

/// Request payload for `POST /api/v1/kinetic/stacks`.
#[derive(Debug, Clone, Deserialize)]
pub struct StackSubmitRequest {
    #[serde(default)]
    pub stack_id: Option<u64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub trunk_branch: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    pub items: Vec<StackSubmitItem>,
}

/// Live PR/review/CI badge record consumed by `arks sl --live`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveBadge {
    pub change_uid: String,
    pub branch: String,
    pub pr_number: u64,
    pub pr_state: String,
    pub base_branch: String,
    pub review_state: String,
    pub ci_status: String,
    pub stack_id: Option<u64>,
}

/// Normalize `/api/v1/kinetic/...` and `/api/v1/repos/<owner>/<repo>/kinetic/...` into the
/// subpath after `/kinetic/`.
pub(crate) fn extract_kinetic_api_subpath(path: &str) -> Option<&str> {
    if let Some(sub) = path.strip_prefix("/api/v1/kinetic/") {
        return Some(sub);
    }
    if let Some(rest) = path.strip_prefix("/api/v1/repos/") {
        let mut parts = rest.splitn(4, '/');
        let _owner = parts.next()?;
        let _repo = parts.next()?;
        let tag = parts.next()?;
        let sub = parts.next()?;
        if tag == "kinetic" {
            return Some(sub);
        }
    }
    None
}

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.trim().is_empty() {
                return Some(v.trim());
            }
        }
    }
    None
}

/// Dispatch `/api/v1/kinetic/*` and `/api/v1/repos/{owner}/{repo}/kinetic/*` routes.
pub fn handle_kinetic_api(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let sub = extract_kinetic_api_subpath(&req.path)?;
    let method = req.method.as_str();

    // Enforce visibility on every Kinetic API request.
    let vis_store = ForgeStore::load_shared(repo.common_dir());
    if vis_store.corrupt {
        return Some(corrupt_store_json_response());
    }
    if let Err(denied) = enforce_read_visibility(&vis_store, req) {
        return Some(denied);
    }

    // Write endpoints require write RBAC and refuse archived repositories.
    if method != "GET" {
        if let Err(denied) = enforce_write_rbac(&vis_store, req) {
            return Some(denied);
        }
        if vis_store.archived {
            return Some(json_response(
                403,
                &serde_json::json!({"ok": false, "error": "Repository is archived (read-only)"}),
            ));
        }
    }
    let pusher = pusher_from_http(&vis_store, req);

    let resp = match (method, sub) {
        ("POST", "push-onto") => {
            let mut parsed: PushOntoRequest = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    return Some(json_response(
                        400,
                        &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
                    ));
                }
            };
            parsed.actor = Some(resolve_kinetic_actor(
                &vis_store,
                req,
                parsed.actor.as_deref(),
                "push-onto",
            ));
            let (status, result) = execute_push_onto_as(repo.common_dir(), &parsed, &pusher);
            Some(json_response(
                status,
                &serde_json::to_value(result).unwrap_or_default(),
            ))
        }
        ("POST", "fabric/sync") => {
            let mut parsed: FabricSyncRequest = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    return Some(json_response(
                        400,
                        &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
                    ));
                }
            };
            if !vis_store.users.is_empty() {
                parsed.actor =
                    resolve_kinetic_actor(&vis_store, req, Some(parsed.actor.as_str()), "agent");
            }
            let (status, result) = handle_fabric_sync_as(repo.common_dir(), &parsed, &pusher);
            Some(json_response(
                status,
                &serde_json::to_value(result).unwrap_or_default(),
            ))
        }
        ("GET", "fabric/list") => {
            let actor = query_value(&req.query, "actor");
            let drafts = list_fabric_drafts(repo, actor);
            Some(json_response(
                200,
                &serde_json::json!({ "ok": true, "drafts": drafts }),
            ))
        }
        ("GET", s) if s.starts_with("fabric/recover/") => {
            let uid = s.trim_start_matches("fabric/recover/");
            let actor = query_value(&req.query, "actor");
            let (status, result) = handle_fabric_recover(repo.common_dir(), uid, actor);
            Some(json_response(
                status,
                &serde_json::to_value(result).unwrap_or_default(),
            ))
        }
        ("GET", "stacks") => {
            let store = ForgeStore::load_shared(repo.common_dir());
            let cursor = query_value(&req.query, "cursor");
            let limit = query_value(&req.query, "limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(30);
            let (slice, next_cursor) =
                crate::kinetic_wave::paginate_cursor(&store.stacks, cursor, limit);
            let mut body = serde_json::json!({ "ok": true, "stacks": slice });
            if let Some(nc) = next_cursor {
                body["next_cursor"] = serde_json::json!(nc);
            }
            Some(json_response(200, &body))
        }
        ("GET", "events") => Some(crate::kinetic_wave::handle_kinetic_events_sse(
            repo.common_dir(),
            req,
        )),
        ("POST", "fabric/gc") => {
            let parsed = serde_json::from_slice::<serde_json::Value>(&req.body)
                .unwrap_or_else(|_| serde_json::json!({}));
            let dry_run = parsed
                .get("dry_run")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let max_age_secs = parsed
                .get("max_age_secs")
                .and_then(|v| v.as_u64())
                .unwrap_or(86_400);
            match crate::kinetic_wave::gc_fabric_refs(repo, max_age_secs, dry_run) {
                Ok(report) => {
                    let who = pusher.verified_user.as_deref().unwrap_or("operator");
                    super::admin_2fa::record_audit(
                        repo.common_dir(),
                        who,
                        "kinetic.fabric.gc",
                        &format!("dry_run={dry_run} pruned={}", report.pruned.len()),
                    );
                    let _ = crate::kinetic_wave::append_kinetic_event(
                        repo.common_dir(),
                        "kinetic.fabric.gc",
                        who,
                        &format!("dry_run={dry_run} pruned={}", report.pruned.len()),
                    );
                    Some(json_response(
                        200,
                        &serde_json::json!({ "ok": true, "report": report }),
                    ))
                }
                Err(e) => Some(json_response(
                    500,
                    &serde_json::json!({ "ok": false, "error": e }),
                )),
            }
        }
        ("POST", "stacks") => {
            let parsed: StackSubmitRequest = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    return Some(json_response(
                        400,
                        &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
                    ));
                }
            };
            Some(upsert_stack(repo, ctx, req, parsed))
        }
        ("POST", s) if s.starts_with("stacks/") && s.ends_with("/land-bottom") => {
            let id_str = s
                .trim_start_matches("stacks/")
                .trim_end_matches("/land-bottom");
            let Ok(stack_id) = id_str.parse::<u64>() else {
                return Some(json_response(
                    400,
                    &serde_json::json!({"ok": false, "error": "invalid stack id"}),
                ));
            };
            let (status, payload) = land_stack_bottom_as(repo, stack_id, &pusher);
            Some(json_response(status, &payload))
        }
        ("GET", "badges") => {
            let store = ForgeStore::load_shared(repo.common_dir());
            let badges = collect_live_badges(&store);
            Some(json_response(
                200,
                &serde_json::json!({ "ok": true, "badges": badges }),
            ))
        }
        ("GET", "graph") => Some(super::kinetic_ui::api_get_graph(repo, &req.query)),
        ("POST", "graph/rebase") => Some(super::kinetic_ui::api_post_graph_rebase(repo, req)),
        ("POST", "graph/undo") => Some(super::kinetic_ui::api_post_graph_undo(repo, req)),
        ("GET", s) if s.starts_with("evolution/") => {
            let uid = s.trim_start_matches("evolution/");
            Some(super::kinetic_ui::api_get_evolution(repo, uid))
        }
        ("GET", "topology") => Some(super::kinetic_ui::api_get_topology(repo)),
        ("GET", "tree") => Some(super::kinetic_api::api_headless_tree(repo, &req.query)),
        ("GET", "blob") => Some(super::kinetic_api::api_headless_blob(repo, &req.query)),
        ("POST", "patch") => Some(super::kinetic_api::api_headless_patch(repo, req)),
        ("POST", "merge-check") => Some(super::kinetic_api::api_headless_merge_check(repo, req)),
        ("POST", "commit") => Some(super::kinetic_api::api_headless_commit(repo, req)),
        ("POST", "attest") => Some(super::kinetic_api::api_headless_post_attest(repo, req)),
        ("GET", "attest") => Some(super::kinetic_api::api_headless_get_attest(
            repo, &req.query,
        )),
        ("POST", "stack") => Some(super::kinetic_api::api_headless_post_stack(repo, ctx, req)),
        _ => Some(crate::web::api::problem::problem_response_with_options(
            404,
            "not-found",
            "Not Found",
            "unknown /api/v1/kinetic endpoint",
            req.path.as_str(),
            Vec::new(),
            Some(false),
            Vec::new(),
        )),
    };
    resp.map(|r| normalize_kinetic_error(r, req.path.as_str()))
}

/// Normalize Kinetic `>=400` JSON errors to RFC 9457 `application/problem+json` while preserving
/// the v2 transition fields `ok: false` and `error` for existing Kinetic clients (K-d).
fn normalize_kinetic_error(resp: HttpResponse, instance: &str) -> HttpResponse {
    if resp.status < 400 || resp.content_type == crate::web::api::problem::PROBLEM_JSON_CONTENT_TYPE
    {
        return resp;
    }
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&resp.body) else {
        return resp;
    };
    if val.get("status").and_then(|v| v.as_str()).is_some() {
        return resp;
    }
    let detail = val
        .get("error")
        .or_else(|| val.get("detail"))
        .or_else(|| val.get("message"))
        .and_then(|v| v.as_str())
        .unwrap_or("request failed")
        .to_string();
    let slug = match resp.status {
        400 => "bad-request",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not-found",
        409 => "conflict",
        422 => "unprocessable-entity",
        503 => "service-unavailable",
        _ => "error",
    };
    let title = match resp.status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let mut obj = serde_json::Map::new();
    obj.insert(
        "type".into(),
        serde_json::json!(format!("https://arks.build/problems/{slug}")),
    );
    obj.insert("title".into(), serde_json::json!(title));
    obj.insert("status".into(), serde_json::json!(resp.status));
    obj.insert("detail".into(), serde_json::json!(detail));
    obj.insert("instance".into(), serde_json::json!(instance));
    obj.insert("message".into(), serde_json::json!(detail));
    obj.insert("error".into(), serde_json::json!(detail));
    obj.insert("ok".into(), serde_json::json!(false));
    if let Some(orig) = val.as_object() {
        for (k, v) in orig {
            obj.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    HttpResponse {
        status: resp.status,
        content_type: crate::web::api::problem::PROBLEM_JSON_CONTENT_TYPE.into(),
        body: serde_json::to_vec_pretty(&serde_json::Value::Object(obj)).unwrap_or(resp.body),
        www_authenticate: resp.www_authenticate,
        extra_headers: resp.extra_headers,
    }
}

pub(crate) fn upsert_stack(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
    submit: StackSubmitRequest,
) -> HttpResponse {
    if submit.items.is_empty() {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "stack items cannot be empty"}),
        );
    }

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return corrupt_store_json_response();
    }
    let actor = super::auth_api::resolve_actor(&store, req)
        .map(|(u, _)| u)
        .or(submit.author)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "developer".to_string());
    let trunk = submit
        .trunk_branch
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| ctx.default_branch.clone());
    let now = now_unix();

    let stack_id = match submit.stack_id {
        Some(existing) if store.stacks.iter().any(|s| s.id == existing) => existing,
        _ => {
            let id = store.next_stack_id.max(1);
            store.next_stack_id = id + 1;
            id
        }
    };

    // Build cascading base branches: item[0] -> trunk, item[i] -> item[i-1].branch.
    let mut stack_items: Vec<StackItemRecord> = Vec::with_capacity(submit.items.len());
    let mut prev_base = trunk.clone();

    for item in &submit.items {
        let base_branch = prev_base.clone();
        // Reuse existing open PR for this head_branch if present; else allocate new PR number.
        let pr_number = if let Some(existing_pr) = store
            .pull_requests
            .iter_mut()
            .find(|pr| pr.head_branch == item.branch)
        {
            existing_pr.title = item.title.clone();
            existing_pr.base_branch = base_branch.clone();
            existing_pr.number
        } else {
            let num = store.next_pr_number.max(1);
            store.next_pr_number = num + 1;
            store.pull_requests.push(PullRequestRecord {
                number: num,
                title: item.title.clone(),
                body: item.body.clone(),
                head_branch: item.branch.clone(),
                base_branch: base_branch.clone(),
                draft: false,
                state: "open".to_string(),
                author: actor.clone(),
                created_at: now,
                inline_comments: Vec::new(),
                reviewers: Vec::new(),
            });
            num
        };

        let pr_state = store
            .pull_requests
            .iter()
            .find(|p| p.number == pr_number)
            .map(|p| p.state.clone())
            .unwrap_or_else(|| "open".to_string());

        stack_items.push(StackItemRecord {
            change_uid: item.change_uid.clone(),
            commit_oid: item.commit_oid.clone(),
            branch: item.branch.clone(),
            base_branch,
            pr_number,
            title: item.title.clone(),
            state: pr_state,
        });
        prev_base = item.branch.clone();
    }

    // Inject synchronized stack navigation table into each PR body.
    sync_pr_stack_tables(&mut store, stack_id, &trunk, &stack_items);

    let title = submit
        .title
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            stack_items
                .first()
                .map(|i| i.title.clone())
                .unwrap_or_else(|| format!("Stack #{stack_id}"))
        });

    let record = StackRecord {
        id: stack_id,
        title,
        trunk_branch: trunk,
        author: actor,
        items: stack_items,
        created_at: now,
        updated_at: now,
    };

    if let Some(existing) = store.stacks.iter_mut().find(|s| s.id == stack_id) {
        *existing = record.clone();
    } else {
        store.stacks.push(record.clone());
    }
    let _ = store.commit();

    json_response(
        201,
        &serde_json::json!({
            "ok": true,
            "stack": record
        }),
    )
}

/// Atomically land the bottom-most open PR of a stack into `trunk_branch` with the given
/// authenticated [`Pusher`], and auto-retarget the next open PR's `base_branch` to `trunk_branch`.
pub fn land_stack_bottom_as(
    repo: &Repository,
    stack_id: u64,
    pusher: &Pusher,
) -> (u16, serde_json::Value) {
    // Phase 1: read stack state lock-free so `ForgeStoreTx` is NEVER held across `RefGateGuard`
    // (`execute_push_onto_as` triggers webhooks which update `ForgeStore`).
    let snapshot = ForgeStore::load_shared(repo.common_dir());
    if snapshot.corrupt {
        return (
            503,
            serde_json::json!({"ok": false, "error": "Service Unavailable: forge metadata store is corrupted"}),
        );
    }
    if snapshot.archived {
        return (
            403,
            serde_json::json!({"ok": false, "error": "Repository is archived (read-only)"}),
        );
    }
    let Some(stack) = snapshot.stacks.iter().find(|s| s.id == stack_id) else {
        return (
            404,
            serde_json::json!({"ok": false, "error": format!("stack #{stack_id} not found")}),
        );
    };
    let trunk_branch = stack.trunk_branch.clone();
    let Some(bottom) = stack.items.iter().find(|i| i.state == "open").cloned() else {
        return (
            409,
            serde_json::json!({"ok": false, "error": "stack has no open items left to land"}),
        );
    };
    drop(snapshot);

    // Phase 2 (`INT-S08`): verify the stack bottom commit exists in ODB; fail closed with 409
    // instead of silently marking the PR merged.
    let item_oid = repo
        .refs()
        .resolve(&format!("refs/heads/{}", bottom.branch))
        .ok()
        .or_else(|| arks_oid::Oid::from_hex(&bottom.commit_oid).ok());

    let Some(commit_oid) = item_oid else {
        return (
            409,
            serde_json::json!({"ok": false, "error": "stack bottom commit does not exist in repository ODB"}),
        );
    };
    let Ok(raw_commit) = repo.get_object(&commit_oid) else {
        return (
            409,
            serde_json::json!({"ok": false, "error": "stack bottom commit does not exist in repository ODB"}),
        );
    };

    let old_base = arks_object::Commit::decode(&raw_commit.payload)
        .ok()
        .and_then(|c| c.parents.first().map(|p| p.to_hex()));
    let push_req = PushOntoRequest {
        target_ref: trunk_branch.clone(),
        old_base_oid: old_base,
        commit_oids: vec![commit_oid.to_hex()],
        pack_b64: String::new(),
        envelopes: Vec::new(),
        actor: Some(
            pusher
                .verified_user
                .clone()
                .unwrap_or_else(|| "stack-land".to_string()),
        ),
        allow_conflicts: false,
    };
    let (code, res) = execute_push_onto_as(repo.common_dir(), &push_req, pusher);
    if code != 200 {
        return (
            code,
            serde_json::json!({
                "ok": false,
                "error": res.message.unwrap_or_else(|| "failed to land bottom commit onto trunk".into()),
                "conflicts": res.conflicts
            }),
        );
    }
    let landed_tip = res.new_tip;

    // Phase 3: persist merged PR/stack state and auto-retarget the next open PR.
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return (
            503,
            serde_json::json!({"ok": false, "error": "Service Unavailable: forge metadata store is corrupted"}),
        );
    }
    let Some(stack_pos) = store.stacks.iter().position(|s| s.id == stack_id) else {
        return (
            404,
            serde_json::json!({"ok": false, "error": format!("stack #{stack_id} not found")}),
        );
    };
    let Some(open_idx) = store.stacks[stack_pos]
        .items
        .iter()
        .position(|i| i.pr_number == bottom.pr_number && i.state == "open")
        .or_else(|| {
            store.stacks[stack_pos]
                .items
                .iter()
                .position(|i| i.state == "open")
        })
    else {
        return (
            409,
            serde_json::json!({"ok": false, "error": "stack has no open items left to land"}),
        );
    };

    // Mark bottom item and its PR as merged.
    store.stacks[stack_pos].items[open_idx].state = "merged".to_string();
    store.stacks[stack_pos].updated_at = now_unix();
    if let Some(pr) = store
        .pull_requests
        .iter_mut()
        .find(|p| p.number == bottom.pr_number)
    {
        pr.state = "merged".to_string();
    }

    // Automatically retarget the next open PR in the stack onto `trunk_branch`!
    let mut retargeted_pr: Option<u64> = None;
    if let Some(next_open_idx) = store.stacks[stack_pos]
        .items
        .iter()
        .enumerate()
        .skip(open_idx + 1)
        .find(|(_, item)| item.state == "open")
        .map(|(idx, _)| idx)
    {
        store.stacks[stack_pos].items[next_open_idx].base_branch = trunk_branch.clone();
        let next_pr_num = store.stacks[stack_pos].items[next_open_idx].pr_number;
        if let Some(pr) = store
            .pull_requests
            .iter_mut()
            .find(|p| p.number == next_pr_num)
        {
            pr.base_branch = trunk_branch.clone();
        }
        retargeted_pr = Some(next_pr_num);
    }

    let updated_items = store.stacks[stack_pos].items.clone();
    sync_pr_stack_tables(&mut store, stack_id, &trunk_branch, &updated_items);
    let updated_stack = store.stacks[stack_pos].clone();
    let _ = store.commit();

    (
        200,
        serde_json::json!({
            "ok": true,
            "landed_pr": bottom.pr_number,
            "landed_change_uid": bottom.change_uid,
            "landed_tip": landed_tip,
            "retargeted_pr": retargeted_pr,
            "retargeted_base": trunk_branch,
            "stack": updated_stack
        }),
    )
}

/// Atomically land the bottom-most open PR of a stack into `trunk_branch` and
/// auto-retarget the next open PR's `base_branch` to `trunk_branch`.
#[allow(dead_code)]
pub fn land_stack_bottom(repo: &Repository, stack_id: u64) -> (u16, serde_json::Value) {
    land_stack_bottom_as(repo, stack_id, &Pusher::local())
}

fn sync_pr_stack_tables(
    store: &mut ForgeStore,
    stack_id: u64,
    trunk: &str,
    items: &[StackItemRecord],
) {
    const MARKER_START: &str = "<!-- arks-stack-table-start -->";
    const MARKER_END: &str = "<!-- arks-stack-table-end -->";

    for (idx, item) in items.iter().enumerate() {
        let mut table = String::new();
        table.push_str(MARKER_START);
        table.push_str(&format!(
            "\n### Stacked PRs (Stack #{stack_id} -> `{trunk}`)\n"
        ));
        for (j, row) in items.iter().enumerate() {
            let pointer = if j == idx { " <- **current**" } else { "" };
            let short_uid: String = row.change_uid.chars().take(8).collect();
            table.push_str(&format!(
                "- #{} [`k-{short_uid}`] `{}` -> `{}` ({}) — {}{pointer}\n",
                row.pr_number, row.branch, row.base_branch, row.state, row.title
            ));
        }
        table.push_str(MARKER_END);

        if let Some(pr) = store
            .pull_requests
            .iter_mut()
            .find(|p| p.number == item.pr_number)
        {
            match (pr.body.find(MARKER_START), pr.body.find(MARKER_END)) {
                (Some(s), Some(e)) if s <= e => {
                    let mut rebuilt = String::new();
                    rebuilt.push_str(pr.body[..s].trim_end());
                    if !rebuilt.is_empty() {
                        rebuilt.push_str("\n\n");
                    }
                    rebuilt.push_str(&table);
                    let tail = pr.body[e + MARKER_END.len()..].trim_start();
                    if !tail.is_empty() {
                        rebuilt.push_str("\n\n");
                        rebuilt.push_str(tail);
                    }
                    pr.body = rebuilt;
                }
                _ if pr.body.trim().is_empty() => {
                    pr.body = table;
                }
                _ => {
                    pr.body = format!("{}\n\n{table}", pr.body.trim_end());
                }
            }
        }
    }
}

fn collect_live_badges(store: &ForgeStore) -> Vec<LiveBadge> {
    let latest_ci = store
        .workflow_runs
        .last()
        .map(|r| {
            if r.exit_code == 0 {
                "pass".to_string()
            } else {
                "fail".to_string()
            }
        })
        .unwrap_or_else(|| "none".to_string());

    let mut latest_review_by_branch: BTreeMap<String, String> = BTreeMap::new();
    for rv in &store.pr_reviews {
        latest_review_by_branch.insert(rv.branch.clone(), rv.state.clone());
    }

    let mut badges = Vec::new();
    let mut seen_prs = std::collections::BTreeSet::new();
    for stack in &store.stacks {
        for item in &stack.items {
            seen_prs.insert(item.pr_number);
            let review_state = latest_review_by_branch
                .get(&item.branch)
                .cloned()
                .unwrap_or_else(|| "pending".to_string());
            badges.push(LiveBadge {
                change_uid: item.change_uid.clone(),
                branch: item.branch.clone(),
                pr_number: item.pr_number,
                pr_state: item.state.clone(),
                base_branch: item.base_branch.clone(),
                review_state,
                ci_status: latest_ci.clone(),
                stack_id: Some(stack.id),
            });
        }
    }
    for pr in &store.pull_requests {
        if seen_prs.contains(&pr.number) {
            continue;
        }
        let review_state = latest_review_by_branch
            .get(&pr.head_branch)
            .cloned()
            .unwrap_or_else(|| "pending".to_string());
        badges.push(LiveBadge {
            change_uid: String::new(),
            branch: pr.head_branch.clone(),
            pr_number: pr.number,
            pr_state: pr.state.clone(),
            base_branch: pr.base_branch.clone(),
            review_state,
            ci_status: latest_ci.clone(),
            stack_id: None,
        });
    }
    badges
}

/// Render strict-CSP SSR page `GET /stacks`.
pub fn render_stacks(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let mut cards = String::new();
    if store.stacks.is_empty() {
        cards.push_str(
            "<div class=\"card\"><div class=\"card-body\">\
             No Kinetic PR stacks submitted yet. Push a stack via <code>arks stack submit</code>.\
             </div></div>",
        );
    } else {
        for stack in &store.stacks {
            let mut rows = String::new();
            for item in &stack.items {
                let short_uid: String = item.change_uid.chars().take(8).collect();
                rows.push_str(&format!(
                    "<tr>\
                       <td class=\"mono\">#{}</td>\
                       <td class=\"mono\">k-{}</td>\
                       <td><strong>{}</strong></td>\
                       <td class=\"mono\">{} &rarr; {}</td>\
                       <td><span class=\"badge\">{}</span></td>\
                     </tr>",
                    item.pr_number,
                    html_escape(&short_uid),
                    html_escape(&item.title),
                    html_escape(&item.branch),
                    html_escape(&item.base_branch),
                    html_escape(&item.state),
                ));
            }
            let has_open = stack.items.iter().any(|i| i.state == "open");
            let land_btn = if has_open {
                format!(
                    "<form method=\"post\" action=\"{m}/stacks/{}/land-bottom\" class=\"u-inline-form\">\
                     {csrf}\
                     <button class=\"btn btn-primary\" type=\"submit\">Land Bottom &amp; Retarget</button>\
                     </form>",
                    stack.id
                )
            } else {
                "<span class=\"badge badge-green\">All Landed</span>".to_string()
            };
            cards.push_str(&format!(
                "<div class=\"card u-mb-4\">\
                 <div class=\"card-header u-flex u-between u-items-center\">\
                   <div><strong>Stack #{}: {}</strong> <span class=\"muted\">by @{} &rarr; {}</span></div>\
                   <div>{land_btn}</div>\
                 </div>\
                 <table class=\"tree-table\">\
                   <thead><tr><th>PR</th><th>ChangeUid</th><th>Title</th><th>Flow</th><th>State</th></tr></thead>\
                   <tbody>{rows}</tbody>\
                 </table></div>",
                stack.id,
                html_escape(&stack.title),
                html_escape(&stack.author),
                html_escape(&stack.trunk_branch),
            ));
        }
    }

    let body = format!(
        "<div class=\"toolbar\"><strong>Kinetic Stacked Pull Requests</strong>\
         <span class=\"muted\">{} stack(s)</span></div>{cards}",
        store.stacks.len()
    );
    super::render_page_ext(
        200,
        ctx,
        crate::web::ui::shell::RepoTab::Custom("Stacks"),
        &format!("Stacks — {}", ctx.name),
        &body,
        &[],
        &[],
    )
}

/// Handle `POST /stacks/<id>/land-bottom` from SSR Web UI with authenticated request identity.
pub fn handle_web_land_stack_bottom_with_req(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    req: Option<&HttpRequest>,
) -> HttpResponse {
    if let Ok(id) = id_str.parse::<u64>() {
        let pusher = match req {
            Some(r) => {
                let store = ctx.forge_store(repo.common_dir());
                pusher_from_http(&store, r)
            }
            None => Pusher::local(),
        };
        let _ = land_stack_bottom_as(repo, id, &pusher);
    }
    ctx.redirect("/stacks")
}

/// Handle `POST /stacks/<id>/land-bottom` from SSR Web UI.
#[allow(dead_code)]
pub fn handle_web_land_stack_bottom(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
) -> HttpResponse {
    handle_web_land_stack_bottom_with_req(repo, ctx, id_str, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn land_stack_bottom_fails_closed_with_409_when_commit_missing_from_odb() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "demo", "Demo").unwrap();
        let repo = Repository::open(&bare).unwrap();
        {
            let mut st = ForgeStore::lock_mut(repo.common_dir());
            st.pull_requests.push(PullRequestRecord {
                number: 1,
                title: "Phantom PR".into(),
                body: String::new(),
                head_branch: "arks/stack/phantom".into(),
                base_branch: "main".into(),
                draft: false,
                state: "open".into(),
                author: "alice".into(),
                created_at: 1,
                inline_comments: Vec::new(),
                reviewers: Vec::new(),
            });
            st.stacks.push(StackRecord {
                id: 1,
                title: "Phantom Stack".into(),
                trunk_branch: "main".into(),
                author: "alice".into(),
                items: vec![StackItemRecord {
                    change_uid: "aaaabbbbccccdddd".into(),
                    commit_oid: "1111111111111111111111111111111111111111".into(),
                    branch: "arks/stack/phantom".into(),
                    base_branch: "main".into(),
                    pr_number: 1,
                    title: "Phantom PR".into(),
                    state: "open".into(),
                }],
                created_at: 1,
                updated_at: 1,
            });
            st.commit().unwrap();
        }

        let (status, payload) = land_stack_bottom(&repo, 1);
        assert_eq!(status, 409);
        assert_eq!(payload["ok"], false);
        assert!(
            payload["error"]
                .as_str()
                .unwrap_or("")
                .contains("does not exist in repository ODB")
        );

        let after = ForgeStore::load_shared(repo.common_dir());
        assert_eq!(after.stacks[0].items[0].state, "open");
        assert_eq!(after.pull_requests[0].state, "open");
    }

    #[test]
    fn multibyte_change_uid_and_reversed_markers_do_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "utf8demo", "Demo").unwrap();
        let repo = Repository::open(&bare).unwrap();

        // 3-byte UTF-8 euro symbols: byte offset 8 falls mid-character and would panic on byte slicing.
        let multibyte_uid = "€€€€€€€€€€";
        let expected_short = "€€€€€€€€";
        let reversed_body =
            "before <!-- arks-stack-table-end --> middle <!-- arks-stack-table-start --> after";

        let item = StackItemRecord {
            change_uid: multibyte_uid.into(),
            commit_oid: "1111111111111111111111111111111111111111".into(),
            branch: "arks/stack/utf8".into(),
            base_branch: "main".into(),
            pr_number: 1,
            title: "Multi-byte UID PR".into(),
            state: "open".into(),
        };

        {
            let mut st = ForgeStore::lock_mut(repo.common_dir());
            st.pull_requests.push(PullRequestRecord {
                number: 1,
                title: "Multi-byte UID PR".into(),
                body: reversed_body.into(),
                head_branch: "arks/stack/utf8".into(),
                base_branch: "main".into(),
                draft: false,
                state: "open".into(),
                author: "alice".into(),
                created_at: 1,
                inline_comments: Vec::new(),
                reviewers: Vec::new(),
            });
            sync_pr_stack_tables(&mut st, 1, "main", std::slice::from_ref(&item));
            assert!(st.pull_requests[0].body.starts_with(reversed_body));
            assert!(
                st.pull_requests[0]
                    .body
                    .contains(&format!("k-{expected_short}"))
            );

            st.stacks.push(StackRecord {
                id: 1,
                title: "UTF-8 Stack".into(),
                trunk_branch: "main".into(),
                author: "alice".into(),
                items: vec![item],
                created_at: 1,
                updated_at: 1,
            });
            st.commit().unwrap();
        }

        let ctx = RepoContext {
            name: "utf8demo".into(),
            description: String::new(),
            default_branch: "main".into(),
            branches: Vec::new(),
            tags: Vec::new(),
            clone_url: "http://127.0.0.1/".into(),
            has_lfs: false,
            mount: crate::web::core::ctx::MountPrefix::root(),
            session: None,
            csrf_override: None,
            htmx: crate::web::core::ctx::HtmxInfo::default(),
            store: None,
        };
        let resp = render_stacks(&repo, &ctx);
        assert_eq!(resp.status, 200);
        let html = String::from_utf8(resp.body).unwrap();
        assert!(html.contains(&format!("k-{expected_short}")));
    }
}
