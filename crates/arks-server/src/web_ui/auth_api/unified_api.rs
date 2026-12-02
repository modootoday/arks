use super::{
    audit_req_meta, corrupt_store_json_response, enforce_read_visibility, enforce_write_rbac,
    json_response, json_serialize_response, sanitize_single_line_label, ssh_key_fingerprint,
    sync_authorized_keys, validate_openssh_public_key,
};
use crate::http::{HttpRequest, HttpResponse};
use crate::web_ui::RepoContext;
use crate::web_ui::store::{
    DeployKeyRecord, ForgeStore, now_unix, parse_form_urlencoded, parse_labels_csv,
};
use arks_repo::Repository;
use std::fs;

/// Unified `/api/v1/*` and GitHub-compatible `/repos/{owner}/{repo}/*` JSON REST API
/// backed by the exact same `ForgeStore` as the Web UI (eliminates :8080 vs :3920 split-brain).
pub fn handle_unified_api(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let path = req.path.as_str();
    if path != "/api/v1" && !path.starts_with("/repos/") && !path.starts_with("/api/v1/") {
        return None;
    }
    if let Err(resp) = crate::web::api::standards::check_body_quota(req) {
        return Some(resp);
    }
    let client_key = req.client_ip().unwrap_or("loopback");
    let rl = crate::web::api::standards::check_api_rate_limit(client_key);
    if !rl.allowed {
        return Some(crate::web::api::standards::rate_limit_exceeded_response(
            path, rl,
        ));
    }
    let mut resp = handle_unified_api_inner(repo, ctx, req)?;
    if req.method == "GET" {
        crate::web::api::standards::apply_etag_and_conditional_get(req, &mut resp);
    }
    crate::web::api::standards::attach_rate_limit_headers(&mut resp, rl);
    Some(resp)
}

fn handle_unified_api_inner(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let path = req.path.as_str();

    // Read-only GET requests must never acquire the per-repo write mutex or deep-clone ForgeStore.
    if req.method == "GET" {
        return handle_unified_api_get(repo, ctx, req);
    }

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.corrupt {
        return Some(corrupt_store_json_response());
    }

    // GitHub-compatible `/repos/{owner}/{repo}/...` bridge for `arks pr` / `arks issue` / `arks release`.
    if let Some(rest) = path.strip_prefix("/repos/") {
        if let Err(denied) = enforce_read_visibility(&store, req) {
            return Some(denied);
        }
        let mut parts = rest.splitn(3, '/');
        let _owner = parts.next().unwrap_or("");
        let _repo_name = parts.next().unwrap_or("");
        let sub = parts.next().unwrap_or("");
        let method = req.method.as_str();
        if store.archived {
            return Some(json_response(
                403,
                &serde_json::json!({"message": "Repository is archived (read-only)"}),
            ));
        }
        if method == "POST" && sub == "issues" {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let title = parsed
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if title.is_empty() {
                return Some(json_response(
                    422,
                    &serde_json::json!({"message": "title is required"}),
                ));
            }
            let body = parsed
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let author = actor.unwrap_or_else(|| "api".into());
            let id = store.create_issue(
                title.to_string(),
                body.clone(),
                author.clone(),
                Vec::new(),
                None,
            );
            let _ = store.commit();
            return Some(json_response(
                201,
                &serde_json::json!({
                    "number": id,
                    "id": id,
                    "title": title,
                    "body": body,
                    "state": "open",
                    "user": { "login": author },
                    "html_url": format!("/issues/{id}"),
                }),
            ));
        }
        if method == "PATCH" {
            if let Some(id_str) = sub.strip_prefix("issues/") {
                if let Ok(id) = id_str.parse::<u64>() {
                    if let Err(resp) = enforce_write_rbac(&store, req) {
                        return Some(resp);
                    }
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&req.body).unwrap_or_default();
                    if let Some(i) = store.issues.iter_mut().find(|i| i.id == id) {
                        if let Some(t) = parsed.get("title").and_then(|v| v.as_str()) {
                            i.title = t.to_string();
                        }
                        if let Some(b) = parsed.get("body").and_then(|v| v.as_str()) {
                            i.body = b.to_string();
                        }
                        if let Some(st) = parsed.get("state").and_then(|v| v.as_str()) {
                            i.state = st.to_string();
                        }
                        let out = serde_json::json!({
                            "number": i.id,
                            "title": i.title,
                            "body": i.body,
                            "state": i.state,
                        });
                        let _ = store.commit();
                        return Some(json_response(200, &out));
                    }
                    return Some(json_response(
                        404,
                        &serde_json::json!({"message": "Not Found"}),
                    ));
                }
            }
        }
        if method == "POST" {
            if let Some(rest_iss) = sub.strip_prefix("issues/") {
                if let Some(id_str) = rest_iss.strip_suffix("/comments") {
                    if let Ok(id) = id_str.parse::<u64>() {
                        let actor = match enforce_write_rbac(&store, req) {
                            Ok(a) => a,
                            Err(resp) => return Some(resp),
                        };
                        let parsed: serde_json::Value =
                            serde_json::from_slice(&req.body).unwrap_or_default();
                        let body = parsed
                            .get("body")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        if body.is_empty() {
                            return Some(json_response(
                                422,
                                &serde_json::json!({"message": "body is required"}),
                            ));
                        }
                        let author = actor.unwrap_or_else(|| "api".into());
                        if store.add_issue_comment(id, author.clone(), body.clone()) {
                            let _ = store.commit();
                            return Some(json_response(
                                201,
                                &serde_json::json!({"body": body, "user": {"login": author}}),
                            ));
                        }
                        return Some(json_response(
                            404,
                            &serde_json::json!({"message": "Not Found"}),
                        ));
                    }
                }
            }
        }
        if method == "POST" && sub == "pulls" {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let title = parsed
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let head = parsed
                .get("head")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let base = parsed
                .get("base")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or(&ctx.default_branch);
            if title.is_empty() || head.is_empty() {
                return Some(json_response(
                    422,
                    &serde_json::json!({"message": "title and head are required"}),
                ));
            }
            let body = parsed
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let draft = parsed
                .get("draft")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let num = store.next_pr_number.max(1);
            store.next_pr_number = num + 1;
            let author = actor.unwrap_or_else(|| "api".into());
            store
                .pull_requests
                .push(crate::web_ui::store::PullRequestRecord {
                    number: num,
                    title: title.to_string(),
                    body: body.clone(),
                    head_branch: head.to_string(),
                    base_branch: base.to_string(),
                    draft,
                    state: "open".into(),
                    author: author.clone(),
                    created_at: now_unix(),
                    inline_comments: Vec::new(),
                    reviewers: Vec::new(),
                });
            let _ = store.commit();
            return Some(json_response(
                201,
                &serde_json::json!({
                    "number": num,
                    "title": title,
                    "body": body,
                    "state": "open",
                    "draft": draft,
                    "head": {"ref": head},
                    "base": {"ref": base},
                    "user": {"login": author},
                    "html_url": format!("/pulls/{head}"),
                }),
            ));
        }
        if method == "POST" && sub == "releases" {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let tag = parsed
                .get("tag_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if tag.is_empty() {
                return Some(json_response(
                    422,
                    &serde_json::json!({"message": "tag_name is required"}),
                ));
            }
            let name = parsed
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(tag)
                .to_string();
            let notes = parsed
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let id = store.next_release_id.max(1);
            store.next_release_id = id + 1;
            let author = actor.unwrap_or_else(|| "api".into());
            store.releases.push(crate::web_ui::store::ReleaseRecord {
                id,
                tag: tag.to_string(),
                title: name.clone(),
                notes: notes.clone(),
                draft: parsed
                    .get("draft")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                prerelease: parsed
                    .get("prerelease")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                author: author.clone(),
                created_at: now_unix(),
                assets: Vec::new(),
            });
            let _ = store.commit();
            let payload = serde_json::json!({
                "action": "published",
                "release": { "id": id, "tag_name": tag, "name": name },
            })
            .to_string();
            let _ = crate::ops::enqueue_job(
                repo.common_dir(),
                "webhook.release",
                serde_json::json!({"event": "release", "payload": payload}),
                5,
            );
            return Some(json_response(
                201,
                &serde_json::json!({
                    "id": id,
                    "tag_name": tag,
                    "name": name,
                    "body": notes,
                    "author": {"login": author},
                    "html_url": "/releases",
                }),
            ));
        }
        if req.method == "POST" && sub == "keys" {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed = match crate::web::api::problem::parse_json_body::<serde_json::Value>(req) {
                Ok(v) => v,
                Err(resp) => return Some(resp),
            };
            let title = parsed
                .get("title")
                .and_then(|v| v.as_str())
                .map(sanitize_single_line_label)
                .unwrap_or_default();
            let raw_key = parsed.get("key").and_then(|v| v.as_str()).unwrap_or("");
            if title.is_empty() || raw_key.trim().is_empty() {
                return Some(crate::web::api::problem::bad_request(
                    path,
                    "title and key are required",
                ));
            }
            let normalized = match validate_openssh_public_key(raw_key) {
                Ok(k) => k,
                Err(e) => return Some(crate::web::api::problem::bad_request(path, &e)),
            };
            let read_only = parsed
                .get("read_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let fp = ssh_key_fingerprint(&normalized).unwrap_or_default();
            let id = store.next_deploy_key_id.max(1);
            store.next_deploy_key_id = id + 1;
            let now = now_unix();
            store.deploy_keys.push(DeployKeyRecord {
                id,
                title: title.clone(),
                public_key: normalized.clone(),
                fingerprint: fp.clone(),
                read_only,
                added_at: now,
            });
            sync_authorized_keys(repo.common_dir(), &store);
            let _ = store.commit();
            let who = actor.unwrap_or_else(|| "api".into());
            crate::web_ui::admin_2fa::record_audit(
                repo.common_dir(),
                &who,
                "auth.deploy_key.added",
                &format!("id={id} fp={fp} {}", audit_req_meta(req)),
            );
            return Some(json_response(
                201,
                &serde_json::json!({
                    "id": id,
                    "title": title,
                    "key": normalized,
                    "fingerprint": fp,
                    "read_only": read_only,
                    "added_at": now,
                }),
            ));
        }
        if req.method == "DELETE" {
            if let Some(id_str) = sub.strip_prefix("keys/") {
                let actor = match enforce_write_rbac(&store, req) {
                    Ok(a) => a,
                    Err(resp) => return Some(resp),
                };
                let Ok(id) = id_str.parse::<u64>() else {
                    return Some(crate::web::api::problem::bad_request(
                        path,
                        "invalid deploy key id",
                    ));
                };
                let before = store.deploy_keys.len();
                store.deploy_keys.retain(|k| k.id != id);
                if store.deploy_keys.len() == before {
                    return Some(crate::web::api::problem::not_found(
                        path,
                        "deploy key not found",
                    ));
                }
                sync_authorized_keys(repo.common_dir(), &store);
                let _ = store.commit();
                let who = actor.unwrap_or_else(|| "api".into());
                crate::web_ui::admin_2fa::record_audit(
                    repo.common_dir(),
                    &who,
                    "auth.deploy_key.deleted",
                    &format!("id={id} {}", audit_req_meta(req)),
                );
                return Some(HttpResponse {
                    status: 204,
                    content_type: "application/json; charset=utf-8".into(),
                    body: Vec::new(),
                    www_authenticate: None,
                    extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
                });
            }
        }
        if method == "POST" && sub == "hooks" {
            let _actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let parsed = match crate::web::api::problem::parse_json_body::<serde_json::Value>(req) {
                Ok(v) => v,
                Err(resp) => return Some(resp),
            };
            let url = parsed
                .get("url")
                .or_else(|| parsed.get("config").and_then(|c| c.get("url")))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Some(crate::web::api::problem::bad_request(
                    path,
                    "webhook url must start with http:// or https://",
                ));
            }
            let secret = parsed
                .get("secret")
                .or_else(|| parsed.get("config").and_then(|c| c.get("secret")))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let events: Vec<String> = parsed
                .get("events")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| e.as_str().map(String::from))
                        .collect()
                })
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| vec!["push".into(), "release".into()]);
            let id = store.next_webhook_id.max(1);
            store.next_webhook_id = id + 1;
            store.webhooks.push(crate::web_ui::store::WebhookRecord {
                id,
                url: url.to_string(),
                secret,
                events: events.clone(),
                active: true,
                created_at: now_unix(),
            });
            let _ = store.commit();
            return Some(json_response(
                201,
                &serde_json::json!({
                    "id": id,
                    "url": url,
                    "events": events,
                    "active": true,
                }),
            ));
        }
        if method == "DELETE" {
            if let Some(id_str) = sub.strip_prefix("hooks/") {
                let _actor = match enforce_write_rbac(&store, req) {
                    Ok(a) => a,
                    Err(resp) => return Some(resp),
                };
                let Ok(id) = id_str.parse::<u64>() else {
                    return Some(crate::web::api::problem::bad_request(
                        path,
                        "invalid webhook id",
                    ));
                };
                let before = store.webhooks.len();
                store.webhooks.retain(|w| w.id != id);
                if store.webhooks.len() == before {
                    return Some(crate::web::api::problem::not_found(
                        path,
                        "webhook not found",
                    ));
                }
                let _ = store.commit();
                return Some(HttpResponse {
                    status: 204,
                    content_type: "application/json; charset=utf-8".into(),
                    body: Vec::new(),
                    www_authenticate: None,
                    extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
                });
            }
        }
        return Some(crate::web::api::problem::not_found(
            path,
            "unknown /repos API endpoint on arks serve listener",
        ));
    }

    if !path.starts_with("/api/v1/") {
        return Some(crate::web::api::problem::method_not_allowed(
            path,
            "GET, HEAD, OPTIONS",
        ));
    }
    if let Err(denied) = enforce_read_visibility(&store, req) {
        return Some(denied);
    }
    if store.archived {
        return Some(crate::web::api::problem::forbidden(
            path,
            "repository is archived (read-only)",
        ));
    }
    if req.method == "DELETE" {
        if let Some(name) = path.strip_prefix("/api/v1/leases/") {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
                return Some(crate::web::api::problem::bad_request(
                    path,
                    "invalid lease name",
                ));
            }
            let mut removed = false;
            for dir in [
                crate::web_ui::store::server_leases_dir(repo.common_dir()),
                crate::web_ui::store::legacy_server_leases_dir(repo.common_dir()),
            ] {
                let lease_path = dir.join(name);
                if lease_path.is_file() {
                    let _ = fs::remove_file(&lease_path);
                    removed = true;
                }
            }
            if removed {
                let who = actor.unwrap_or_else(|| "api".into());
                drop(store);
                crate::web_ui::admin_2fa::record_audit(
                    repo.common_dir(),
                    &who,
                    "lease.force_unlocked",
                    name,
                );
                return Some(json_response(
                    200,
                    &serde_json::json!({"deleted": true, "lease": name}),
                ));
            }
            return Some(crate::web::api::problem::not_found(path, "lease not found"));
        }
    }
    match (req.method.as_str(), path) {
        ("POST", "/api/v1/issues") => {
            let actor = match enforce_write_rbac(&store, req) {
                Ok(a) => a,
                Err(resp) => return Some(resp),
            };
            let is_form = req.header("content-type").is_some_and(|ct| {
                ct.to_ascii_lowercase()
                    .starts_with("application/x-www-form-urlencoded")
            });
            let parsed: serde_json::Value = if is_form {
                let f = parse_form_urlencoded(&req.body);
                serde_json::to_value(f).unwrap_or_default()
            } else {
                match crate::web::api::parse_json_body::<serde_json::Value>(req) {
                    Ok(v) => v,
                    Err(resp) => return Some(resp),
                }
            };
            let title = parsed
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if title.is_empty() {
                return Some(crate::web::api::problem::bad_request(
                    path,
                    "title is required",
                ));
            }
            let body = parsed
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let author = actor
                .or_else(|| {
                    parsed
                        .get("author")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                })
                .unwrap_or_else(|| "api".into());
            let labels = parsed
                .get("labels")
                .and_then(|v| v.as_str())
                .map(parse_labels_csv)
                .unwrap_or_default();
            let id = store.create_issue(title.to_string(), body, author, labels, None);
            let created = store.issues.iter().find(|i| i.id == id).cloned();
            let _ = store.commit();
            Some(json_serialize_response(201, &created))
        }
        _ => Some(crate::web::api::problem::not_found(
            path,
            "unknown /api/v1 endpoint",
        )),
    }
}

/// Lock-free GET dispatch for `/repos/{owner}/{repo}/*` and `/api/v1/*` using
/// shared cached [`Arc<ForgeStore>`](ForgeStore::load_shared).
fn handle_unified_api_get(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let path = req.path.as_str();
    let store = ForgeStore::load_shared(repo.common_dir());
    if store.corrupt {
        return Some(corrupt_store_json_response());
    }

    if let Some(rest) = path.strip_prefix("/repos/") {
        if let Err(denied) = enforce_read_visibility(&store, req) {
            return Some(denied);
        }
        let mut parts = rest.splitn(3, '/');
        let _owner = parts.next().unwrap_or("");
        let _repo_name = parts.next().unwrap_or("");
        let sub = parts.next().unwrap_or("");
        if sub.is_empty() {
            return Some(json_response(
                200,
                &serde_json::json!({
                    "name": ctx.name,
                    "description": ctx.description,
                    "default_branch": ctx.default_branch,
                    "private": store.visibility == "private",
                    "archived": store.archived,
                }),
            ));
        }
        if sub == "keys" {
            let items: Vec<serde_json::Value> = store
                .deploy_keys
                .iter()
                .map(|k| {
                    serde_json::json!({
                        "id": k.id,
                        "title": k.title,
                        "key": k.public_key,
                        "fingerprint": k.fingerprint,
                        "read_only": k.read_only,
                        "added_at": k.added_at,
                    })
                })
                .collect();
            return Some(json_response(200, &serde_json::Value::Array(items)));
        }
        if sub == "hooks" {
            let items: Vec<serde_json::Value> = store
                .webhooks
                .iter()
                .map(|w| {
                    serde_json::json!({
                        "id": w.id,
                        "url": w.url,
                        "events": w.events,
                        "active": w.active,
                        "created_at": w.created_at,
                    })
                })
                .collect();
            return Some(json_response(200, &serde_json::Value::Array(items)));
        }
        if sub == "issues" {
            let params = crate::web::api::standards::PageParams::from_query(&req.query);
            let (slice, total) = crate::web::api::standards::paginate_slice(&store.issues, params);
            let items: Vec<serde_json::Value> = slice
                .iter()
                .map(|i| {
                    serde_json::json!({
                        "number": i.id,
                        "id": i.id,
                        "title": i.title,
                        "body": i.body,
                        "state": i.state,
                        "user": { "login": i.author },
                        "labels": i.labels.iter().map(|l| serde_json::json!({"name": l})).collect::<Vec<_>>(),
                        "html_url": format!("/issues/{}", i.id),
                    })
                })
                .collect();
            let mut resp = json_response(200, &serde_json::Value::Array(items));
            crate::web::api::standards::attach_pagination_headers(&mut resp, path, params, total);
            return Some(resp);
        }
        if let Some(id_str) = sub.strip_prefix("issues/") {
            if let Ok(id) = id_str.parse::<u64>() {
                if let Some(i) = store.issues.iter().find(|i| i.id == id) {
                    return Some(json_response(
                        200,
                        &serde_json::json!({
                            "number": i.id,
                            "id": i.id,
                            "title": i.title,
                            "body": i.body,
                            "state": i.state,
                            "user": { "login": i.author },
                            "labels": i.labels.iter().map(|l| serde_json::json!({"name": l})).collect::<Vec<_>>(),
                            "html_url": format!("/issues/{}", i.id),
                        }),
                    ));
                }
                return Some(json_response(
                    404,
                    &serde_json::json!({"message": "Not Found"}),
                ));
            }
        }
        if sub == "pulls" {
            let items: Vec<serde_json::Value> = store
                .pull_requests
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "number": p.number,
                        "id": p.number,
                        "title": p.title,
                        "body": p.body,
                        "state": p.state,
                        "head": { "ref": p.head_branch },
                        "base": { "ref": p.base_branch },
                        "user": { "login": p.author },
                        "html_url": format!("/pulls/{}", p.head_branch),
                    })
                })
                .collect();
            return Some(json_response(200, &serde_json::Value::Array(items)));
        }
        if sub == "releases" {
            let items: Vec<serde_json::Value> = store
                .releases
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "id": r.id,
                        "tag_name": r.tag,
                        "name": r.title,
                        "body": r.notes,
                        "author": { "login": r.author },
                        "html_url": "/releases",
                    })
                })
                .collect();
            return Some(json_response(200, &serde_json::Value::Array(items)));
        }
        if sub == "actions/runs" {
            let runs: Vec<serde_json::Value> = store
                .workflow_runs
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "id": r.id,
                        "name": r.workflow,
                        "status": r.status,
                        "conclusion": r.status,
                        "created_at": r.started_at,
                        "html_url": format!("/actions/runs/{}", r.id),
                    })
                })
                .collect();
            return Some(json_response(
                200,
                &serde_json::json!({
                    "total_count": runs.len(),
                    "workflow_runs": runs,
                }),
            ));
        }
        return Some(crate::web::api::problem::not_found(
            path,
            "unknown /repos API endpoint on arks serve listener",
        ));
    }

    // Public discovery and OpenAPI 3.1.0 specification (RA-OAS-2, RA-DSC-1).
    if path == "/api/v1" {
        return Some(json_response(
            200,
            &serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "openapi": "/api/v1/openapi.json",
                "health": "/healthz",
                "livez": "/livez",
                "readyz": "/readyz",
            }),
        ));
    }
    if path == "/api/v1/openapi.json" {
        return Some(HttpResponse {
            status: 200,
            content_type: "application/json; charset=utf-8".into(),
            body: crate::web::api::openapi_json_pretty(true).into_bytes(),
            www_authenticate: None,
            extra_headers: vec![
                ("X-Content-Type-Options".into(), "nosniff".into()),
                ("Cache-Control".into(), "no-cache".into()),
            ],
        });
    }

    if let Err(denied) = enforce_read_visibility(&store, req) {
        return Some(denied);
    }
    match path {
        "/api/v1/repo" => Some(json_response(
            200,
            &serde_json::json!({
                "name": ctx.name,
                "description": ctx.description,
                "default_branch": ctx.default_branch,
                "archived": store.archived,
                "branches": ctx.branches.len(),
                "tags": ctx.tags.len(),
                "issues_count": store.issues.len(),
                "releases_count": store.releases.len(),
            }),
        )),
        "/api/v1/leases" => {
            let mut leases = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            for lease_dir in [
                crate::web_ui::store::server_leases_dir(repo.common_dir()),
                crate::web_ui::store::legacy_server_leases_dir(repo.common_dir()),
            ] {
                if let Ok(entries) = fs::read_dir(&lease_dir) {
                    for entry in entries.flatten() {
                        if entry.path().is_file() {
                            let name = entry.file_name().to_string_lossy().to_string();
                            if seen.insert(name.clone()) {
                                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                                leases.push(serde_json::json!({ "name": name, "bytes": size }));
                            }
                        }
                    }
                }
            }
            Some(json_response(200, &serde_json::Value::Array(leases)))
        }
        "/api/v1/issues" => Some(json_serialize_response(200, &store.issues)),
        "/api/v1/pulls" => Some(json_serialize_response(200, &store.pull_requests)),
        "/api/v1/releases" => Some(json_serialize_response(200, &store.releases)),
        _ => Some(crate::web::api::problem::not_found(
            path,
            "unknown /api/v1 endpoint",
        )),
    }
}
