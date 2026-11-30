//! `K-Forge` Kinetic HTTP API (`push --onto`, Commit Fabric, Native Stacked PRs,
//! live PR/CI badges) and strict-CSP `/stacks` SSR Web UI.
//!
//! All write routes enforce RBAC (`enforce_write_rbac`) and archived-repository
//! immutability (`403 Forbidden`); all read routes enforce private-repository visibility.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.2, §8.3.

use super::auth_api::{enforce_read_visibility, enforce_write_rbac, json_response};
use super::store::{ForgeStore, PullRequestRecord, StackItemRecord, StackRecord, now_unix};
use super::{ActiveTab, RepoContext, html_escape, redirect_see_other, render_page};
use crate::fabric::{
    FabricSyncRequest, handle_fabric_recover, handle_fabric_sync, list_fabric_drafts,
};
use crate::http::{HttpRequest, HttpResponse};
use crate::push_onto::{PushOntoRequest, execute_push_onto};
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

    match (method, sub) {
        ("POST", "push-onto") => {
            let parsed: PushOntoRequest = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    return Some(json_response(
                        400,
                        &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
                    ));
                }
            };
            let (status, result) = execute_push_onto(repo.common_dir(), &parsed);
            Some(json_response(
                status,
                &serde_json::to_value(result).unwrap_or_default(),
            ))
        }
        ("POST", "fabric/sync") => {
            let parsed: FabricSyncRequest = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    return Some(json_response(
                        400,
                        &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
                    ));
                }
            };
            let (status, result) = handle_fabric_sync(repo.common_dir(), &parsed);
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
            Some(json_response(
                200,
                &serde_json::json!({ "ok": true, "stacks": store.stacks }),
            ))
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
            let (status, payload) = land_stack_bottom(repo, stack_id);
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
        _ => None,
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

/// Atomically land the bottom-most open PR of a stack into `trunk_branch` and
/// auto-retarget the next open PR's `base_branch` to `trunk_branch`.
pub fn land_stack_bottom(repo: &Repository, stack_id: u64) -> (u16, serde_json::Value) {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let Some(stack_pos) = store.stacks.iter().position(|s| s.id == stack_id) else {
        return (
            404,
            serde_json::json!({"ok": false, "error": format!("stack #{stack_id} not found")}),
        );
    };

    let trunk_branch = store.stacks[stack_pos].trunk_branch.clone();
    let Some(open_idx) = store.stacks[stack_pos]
        .items
        .iter()
        .position(|i| i.state == "open")
    else {
        return (
            409,
            serde_json::json!({"ok": false, "error": "stack has no open items left to land"}),
        );
    };

    let bottom = store.stacks[stack_pos].items[open_idx].clone();

    // Advance trunk ref in Git ODB if the stack item's branch or commit exists in the repo.
    let item_oid = repo
        .refs()
        .resolve(&format!("refs/heads/{}", bottom.branch))
        .ok()
        .or_else(|| arks_oid::Oid::from_hex(&bottom.commit_oid).ok());

    let mut landed_tip: Option<String> = None;
    if let Some(commit_oid) = item_oid {
        if repo.get_object(&commit_oid).is_ok() {
            let old_base = repo
                .get_object(&commit_oid)
                .ok()
                .and_then(|raw| arks_object::Commit::decode(&raw.payload).ok())
                .and_then(|c| c.parents.first().map(|p| p.to_hex()));
            let push_req = PushOntoRequest {
                target_ref: trunk_branch.clone(),
                old_base_oid: old_base,
                commit_oids: vec![commit_oid.to_hex()],
                pack_b64: String::new(),
                envelopes: Vec::new(),
                actor: Some("stack-land".to_string()),
                allow_conflicts: false,
            };
            let (code, res) = execute_push_onto(repo.common_dir(), &push_req);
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
            landed_tip = res.new_tip;
        }
    }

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
            let short_uid = &row.change_uid[..8.min(row.change_uid.len())];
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
            if let (Some(s), Some(e)) = (pr.body.find(MARKER_START), pr.body.find(MARKER_END)) {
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
            } else if pr.body.trim().is_empty() {
                pr.body = table;
            } else {
                pr.body = format!("{}\n\n{table}", pr.body.trim_end());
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
    let store = ForgeStore::load_shared(repo.common_dir());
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
                let short_uid = &item.change_uid[..8.min(item.change_uid.len())];
                rows.push_str(&format!(
                    "<tr>\
                       <td class=\"mono\">#{}</td>\
                       <td class=\"mono\">k-{}</td>\
                       <td><strong>{}</strong></td>\
                       <td class=\"mono\">{} &rarr; {}</td>\
                       <td><span class=\"badge\">{}</span></td>\
                     </tr>",
                    item.pr_number,
                    html_escape(short_uid),
                    html_escape(&item.title),
                    html_escape(&item.branch),
                    html_escape(&item.base_branch),
                    html_escape(&item.state),
                ));
            }
            let has_open = stack.items.iter().any(|i| i.state == "open");
            let land_btn = if has_open {
                format!(
                    "<form method=\"post\" action=\"/stacks/{}/land-bottom\" style=\"display:inline\">\
                     <button class=\"btn btn-primary\" type=\"submit\">Land Bottom &amp; Retarget</button>\
                     </form>",
                    stack.id
                )
            } else {
                "<span class=\"badge badge-green\">All Landed</span>".to_string()
            };
            cards.push_str(&format!(
                "<div class=\"card\" style=\"margin-bottom:16px\">\
                 <div class=\"card-header\" style=\"display:flex;justify-content:space-between;align-items:center\">\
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
    render_page(
        200,
        ctx,
        ActiveTab::Pulls,
        &format!("Stacks — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /stacks/<id>/land-bottom` from SSR Web UI.
pub fn handle_web_land_stack_bottom(repo: &Repository, id_str: &str) -> HttpResponse {
    if let Ok(id) = id_str.parse::<u64>() {
        let _ = land_stack_bottom(repo, id);
    }
    redirect_see_other("/stacks")
}
