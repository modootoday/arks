//! JSON-RPC 2.0 and Model Context Protocol (MCP) codec, schema catalog, resources,
//! and read-only repository query handlers.

#![forbid(unsafe_code)]

use crate::cmd::kinetic::{
    build_revset_ctx, colocated, commit_subject, evaluate_revset_with_git_fallback,
    load_view_and_dag_readonly,
};
use crate::cmd::mcp::{
    McpContext, ToolError, collect_repo_files, count_kinetic_conflicts, decode_uri_rel_path,
    exec_err, flatten_commit_blobs, open_repo_at, repo_work_tree, resolve_any_commit,
    resolve_confined_path, tools, validate_rel_segments,
};
use crate::cmd::policy::policy_show_value;
use crate::cmd::status_report::{self, Untracked};
use crate::cmd::unified_diff::{StatChange, stat_change, write_file_patch_ctx};
use crate::error::{classify_error_code, error_hint_for};
use arks_kinetic::{
    KineticStore, is_kinetic_enabled, lane_status, list_lanes, list_workspace_records,
    workspaces_dir,
};
use arks_lease::{IntentLeaseStore, validate_rel_prefix};
use arks_object::Commit;
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_revset::evaluate;
use base64::Engine as _;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs;

pub const JSONRPC_VERSION: &str = "2.0";
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub const ERR_PARSE: i64 = -32700;
pub const ERR_INVALID_REQUEST: i64 = -32600;
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID_PARAMS: i64 = -32602;
pub const ERR_INTERNAL: i64 = -32603;
pub const ERR_UNAUTHORIZED: i64 = -32001;

const MAX_RESOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LISTED_FILES: usize = 128;
const MAX_DIFF_PATCH_BYTES: usize = 512 * 1024;

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i64, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data,
            }),
        }
    }

    pub fn error_code(&self) -> Option<i64> {
        self.error.as_ref().map(|e| e.code)
    }
}

/// Dispatch one raw JSON-RPC 2.0 message string; returns `None` for notifications.
pub fn handle_raw_message(raw: &str, ctx: &McpContext) -> Option<JsonRpcResponse> {
    arks_index::forget_seen_indexes();
    let parsed: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            return Some(JsonRpcResponse::err(
                Value::Null,
                ERR_PARSE,
                "parse error: invalid JSON payload",
                Some(json!({ "detail": e.to_string() })),
            ));
        }
    };
    let Some(obj) = parsed.as_object() else {
        return Some(JsonRpcResponse::err(
            Value::Null,
            ERR_INVALID_REQUEST,
            "invalid request: expected JSON object",
            None,
        ));
    };
    let has_id = obj.contains_key("id");
    let id = match obj.get("id") {
        Some(v) if matches!(v, Value::Null | Value::Number(_) | Value::String(_)) => v.clone(),
        Some(_) => {
            return Some(JsonRpcResponse::err(
                Value::Null,
                ERR_INVALID_REQUEST,
                "invalid request: `id` must be string, number, or null",
                None,
            ));
        }
        None => Value::Null,
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some(JSONRPC_VERSION) {
        return Some(JsonRpcResponse::err(
            id,
            ERR_INVALID_REQUEST,
            "invalid request: `jsonrpc` must be \"2.0\"",
            None,
        ));
    }
    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return Some(JsonRpcResponse::err(
            id,
            ERR_INVALID_REQUEST,
            "invalid request: `method` must be a non-empty string",
            None,
        ));
    };
    if !has_id {
        return None;
    }
    Some(dispatch_request(id, method, obj.get("params"), ctx))
}

fn dispatch_request(
    id: Value,
    method: &str,
    params: Option<&Value>,
    ctx: &McpContext,
) -> JsonRpcResponse {
    match method {
        "initialize" => JsonRpcResponse::ok(
            id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": { "listChanged": false },
                    "resources": { "subscribe": false, "listChanged": false }
                },
                "serverInfo": { "name": "arks-mcp", "version": env!("CARGO_PKG_VERSION") }
            }),
        ),
        "notifications/initialized" | "initialized" | "ping" => JsonRpcResponse::ok(id, json!({})),
        "tools/list" => JsonRpcResponse::ok(
            id,
            json!({ "tools": tool_definitions_for_mode(ctx.allow_write) }),
        ),
        "tools/call" => handle_tools_call(id, params, ctx),
        "resources/list" => match list_resources(ctx) {
            Ok(res) => JsonRpcResponse::ok(id, res),
            Err(e) => map_tool_error(id, e),
        },
        "resources/templates/list" => JsonRpcResponse::ok(
            id,
            json!({ "resourceTemplates": resource_template_definitions() }),
        ),
        "resources/read" => handle_resources_read(id, params, ctx),
        _ => JsonRpcResponse::err(
            id,
            ERR_METHOD_NOT_FOUND,
            format!("method not found: `{method}`"),
            None,
        ),
    }
}

fn handle_tools_call(id: Value, params: Option<&Value>, ctx: &McpContext) -> JsonRpcResponse {
    let Some(obj) = params.and_then(Value::as_object) else {
        return JsonRpcResponse::err(
            id,
            ERR_INVALID_PARAMS,
            "invalid params: `tools/call` requires a params object",
            None,
        );
    };
    let Some(name) = obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return JsonRpcResponse::err(
            id,
            ERR_INVALID_PARAMS,
            "invalid params: `name` must be a non-empty string",
            None,
        );
    };
    let empty_map = Map::new();
    let arguments = match obj.get("arguments") {
        None | Some(Value::Null) => &empty_map,
        Some(Value::Object(map)) => map,
        Some(_) => {
            return JsonRpcResponse::err(
                id,
                ERR_INVALID_PARAMS,
                "invalid params: `arguments` must be a JSON object",
                None,
            );
        }
    };
    // Every tool schema says `additionalProperties: false`; hold calls to it, so
    // a mistyped argument name is an error and not a silent default (#994).
    if let Some(unknown) = unknown_tool_argument(name, arguments) {
        return JsonRpcResponse::err(
            id,
            ERR_INVALID_PARAMS,
            format!("invalid params: unknown argument `{unknown}` for tool `{name}`"),
            None,
        );
    }
    match tools::call_tool(ctx, name, arguments) {
        Ok(structured) => {
            let text = serde_json::to_string_pretty(&structured)
                .unwrap_or_else(|_| structured.to_string());
            JsonRpcResponse::ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": structured,
                    "isError": false
                }),
            )
        }
        Err(ToolError::PolicyDenied(msg)) => {
            let classified = classify_error_code(&msg);
            let code = if classified == "error" {
                "policy_denied"
            } else {
                classified
            };
            let mut data = Map::new();
            data.insert("code".into(), json!(code));
            if let Some(hint) = error_hint_for(&msg, code) {
                data.insert("hint".into(), json!(hint));
            }
            JsonRpcResponse::err(id, ERR_UNAUTHORIZED, msg, Some(Value::Object(data)))
        }
        Err(ToolError::InvalidParams(msg)) => JsonRpcResponse::err(
            id,
            ERR_INVALID_PARAMS,
            msg,
            Some(json!({ "code": "invalid_params" })),
        ),
        Err(ToolError::Exec(msg)) => {
            let code = classify_error_code(&msg);
            let mut sc = json!({ "ok": false, "error": msg, "error_code": code });
            if let Some(hint) = error_hint_for(&msg, code) {
                sc["hint"] = json!(hint);
            }
            JsonRpcResponse::ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": msg }],
                    "structuredContent": sc,
                    "isError": true
                }),
            )
        }
    }
}

fn handle_resources_read(id: Value, params: Option<&Value>, ctx: &McpContext) -> JsonRpcResponse {
    let Some(uri) = params
        .and_then(Value::as_object)
        .and_then(|o| o.get("uri"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return JsonRpcResponse::err(
            id,
            ERR_INVALID_PARAMS,
            "invalid params: `resources/read` requires string `uri`",
            None,
        );
    };
    match read_resource(ctx, uri) {
        Ok(res) => JsonRpcResponse::ok(id, res),
        Err(e) => map_tool_error(id, e),
    }
}

fn map_tool_error(id: Value, err: ToolError) -> JsonRpcResponse {
    match err {
        ToolError::PolicyDenied(msg) => {
            let classified = classify_error_code(&msg);
            let code = if classified == "error" {
                "policy_denied"
            } else {
                classified
            };
            JsonRpcResponse::err(id, ERR_UNAUTHORIZED, msg, Some(json!({ "code": code })))
        }
        ToolError::InvalidParams(msg) => JsonRpcResponse::err(
            id,
            ERR_INVALID_PARAMS,
            msg,
            Some(json!({ "code": "invalid_params" })),
        ),
        ToolError::Exec(msg) => {
            let code = classify_error_code(&msg);
            JsonRpcResponse::err(id, ERR_INTERNAL, msg, Some(json!({ "code": code })))
        }
    }
}

pub fn resource_template_definitions() -> Value {
    json!([{
        "uriTemplate": "arks://repo/file/{path}",
        "name": "Repository File",
        "description": "Read a repository-root confined file at the given relative path",
        "mimeType": "text/plain"
    }])
}

pub fn list_resources(ctx: &McpContext) -> Result<Value, ToolError> {
    let repo = open_repo_at(&ctx.repo_path)?;
    let mut resources = vec![
        json!({"uri": "arks://repo/status", "name": "Repository Status", "mimeType": "application/json"}),
        json!({"uri": "arks://repo/smartlog", "name": "Kinetic Smartlog", "mimeType": "application/json"}),
        json!({"uri": "arks://repo/conflicts", "name": "Active Conflicts", "mimeType": "application/json"}),
    ];
    if let Ok(wt) = repo_work_tree(&repo) {
        let mut files = Vec::new();
        collect_repo_files(&wt, &wt, &mut files, MAX_LISTED_FILES);
        files.sort();
        for rel in files {
            resources.push(json!({"uri": format!("arks://repo/file/{rel}"), "name": rel, "mimeType": "text/plain"}));
        }
    }
    // Templates are served by `resources/templates/list` only (#994).
    Ok(json!({ "resources": resources }))
}

pub fn read_resource(ctx: &McpContext, uri: &str) -> Result<Value, ToolError> {
    match uri {
        "arks://repo/status" => json_resource(uri, query_status(ctx)?),
        "arks://repo/smartlog" => json_resource(uri, query_smartlog(ctx, None, false, 100)?),
        "arks://repo/conflicts" => json_resource(uri, query_conflict_list(ctx)?),
        _ => {
            let Some(encoded_rel) = uri.strip_prefix("arks://repo/file/") else {
                return Err(ToolError::InvalidParams(format!(
                    "unsupported resource URI `{uri}`"
                )));
            };
            let decoded_rel = decode_uri_rel_path(encoded_rel)?;
            let repo = open_repo_at(&ctx.repo_path)?;
            let wt = repo_work_tree(&repo)?;
            let resolved = resolve_confined_path(&wt, &decoded_rel, false)?;
            let meta = fs::metadata(&resolved)
                .map_err(|e| ToolError::Exec(format!("failed to stat `{decoded_rel}`: {e}")))?;
            if !meta.is_file() {
                return Err(ToolError::Exec(format!(
                    "not a regular file: `{decoded_rel}`"
                )));
            }
            if meta.len() > MAX_RESOURCE_FILE_BYTES {
                return Err(ToolError::Exec(format!(
                    "file `{decoded_rel}` exceeds {MAX_RESOURCE_FILE_BYTES} byte resource limit"
                )));
            }
            let bytes = fs::read(&resolved)
                .map_err(|e| ToolError::Exec(format!("failed to read `{decoded_rel}`: {e}")))?;
            match String::from_utf8(bytes) {
                Ok(text) => Ok(
                    json!({ "contents": [{ "uri": uri, "mimeType": "text/plain", "text": text }] }),
                ),
                Err(err) => {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(err.into_bytes());
                    Ok(
                        json!({ "contents": [{ "uri": uri, "mimeType": "application/octet-stream", "blob": b64 }] }),
                    )
                }
            }
        }
    }
}

fn json_resource(uri: &str, val: Value) -> Result<Value, ToolError> {
    let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
    Ok(json!({ "contents": [{ "uri": uri, "mimeType": "application/json", "text": text }] }))
}

pub(crate) fn query_status(ctx: &McpContext) -> Result<Value, ToolError> {
    let repo = open_repo_at(&ctx.repo_path)?;
    let kinetic_enabled = is_kinetic_enabled(repo.common_dir());
    let head_oid = repo.head_oid().ok().map(|o| o.to_hex());
    let branch = match repo.head_target() {
        Ok(RefTarget::Symbolic(r)) => Some(r.strip_prefix("refs/heads/").unwrap_or(&r).to_string()),
        _ => None,
    };
    let (staged, unstaged, modified, untracked, classic_conflicts) =
        match status_report::collect(&repo, Untracked::All) {
            Ok(data) => {
                let mut mod_set: BTreeSet<String> = data.staged.keys().cloned().collect();
                mod_set.extend(data.unstaged.keys().cloned());
                let st: BTreeMap<String, String> = data
                    .staged
                    .into_iter()
                    .map(|(k, v)| (k, v.to_string()))
                    .collect();
                let us: BTreeMap<String, String> = data
                    .unstaged
                    .into_iter()
                    .map(|(k, v)| (k, v.to_string()))
                    .collect();
                (
                    st,
                    us,
                    mod_set.into_iter().collect(),
                    data.untracked,
                    data.unmerged.len(),
                )
            }
            Err(_) => (
                BTreeMap::new(),
                BTreeMap::new(),
                Vec::new(),
                Vec::new(),
                colocated::list_classic_unmerged_paths(&repo).len(),
            ),
        };
    let k_conflicts = if kinetic_enabled {
        count_kinetic_conflicts(&repo)
    } else {
        0
    };
    let leases = IntentLeaseStore::open(repo.common_dir())
        .map(|s| s.list_active().len())
        .unwrap_or(0);
    let repo_root = repo_work_tree(&repo)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| repo.git_dir().display().to_string());
    Ok(json!({
        "ok": true, "repo_root": repo_root, "kinetic_enabled": kinetic_enabled,
        "branch": branch, "head_oid": head_oid, "staged": staged, "unstaged": unstaged,
        "modified": modified, "untracked": untracked,
        "active_conflicts_count": k_conflicts + classic_conflicts,
        "active_intent_leases_count": leases
    }))
}

pub(crate) fn query_smartlog(
    ctx: &McpContext,
    revset_arg: Option<&str>,
    show_all: bool,
    limit: usize,
) -> Result<Value, ToolError> {
    let repo = open_repo_at(&ctx.repo_path)?;
    if is_kinetic_enabled(repo.common_dir()) {
        let Some(kstore) = KineticStore::open_readonly(repo.common_dir()).map_err(exec_err)? else {
            return Err(ToolError::Exec("Kinetic store unavailable".into()));
        };
        let (_, view, dag) = load_view_and_dag_readonly(&repo, &kstore).map_err(exec_err)?;
        let rctx = build_revset_ctx(&repo, &kstore, &dag, &view);
        let expr = revset_arg.unwrap_or(if show_all {
            "all()"
        } else {
            "trunk() | mutable() | @"
        });
        let oids = evaluate_revset_with_git_fallback(expr, &repo, &rctx)
            .map_err(|e| ToolError::Exec(e.to_string()))?;
        let wc_hex = colocated::current_wc_oid_for_repo(&repo, &view).map(|o| o.to_hex());
        let mut entries = Vec::with_capacity(oids.len().min(limit));
        for oid in oids.into_iter().take(limit) {
            let hex = oid.to_hex();
            let env = kstore
                .get_or_synth_envelope(&repo, &oid)
                .map_err(exec_err)?;
            let commit = Commit::decode(&repo.get_object(&oid).map_err(exec_err)?.payload)
                .map_err(exec_err)?;
            entries.push(json!({
                "oid": hex, "change_uid": env.change_uid.to_base32(),
                "summary": commit_subject(&commit.message),
                "parents": commit.parents.iter().map(Oid::to_hex).collect::<Vec<_>>(),
                "is_current": wc_hex.as_deref() == Some(hex.as_str()),
                "has_conflicts": env.has_conflicts()
            }));
        }
        return Ok(json!({ "ok": true, "kinetic_enabled": true, "entries": entries }));
    }
    let mut entries = Vec::new();
    if let Ok(head_oid) = repo.head_oid() {
        let head_hex = head_oid.to_hex();
        let (mut visited, mut queue) = (HashSet::new(), VecDeque::new());
        visited.insert(head_oid);
        queue.push_back(head_oid);
        while let Some(oid) = queue.pop_front() {
            if entries.len() >= limit {
                break;
            }
            let Ok(raw) = repo.get_object(&oid) else {
                continue;
            };
            let Ok(commit) = Commit::decode(&raw.payload) else {
                continue;
            };
            let hex = oid.to_hex();
            for p in &commit.parents {
                if visited.insert(*p) {
                    queue.push_back(*p);
                }
            }
            entries.push(json!({
                "oid": hex, "change_uid": Value::Null,
                "summary": commit_subject(&commit.message),
                "parents": commit.parents.iter().map(Oid::to_hex).collect::<Vec<_>>(),
                "is_current": hex == head_hex, "has_conflicts": false
            }));
        }
    }
    Ok(json!({ "ok": true, "kinetic_enabled": false, "entries": entries }))
}

pub(crate) fn query_conflict_list(ctx: &McpContext) -> Result<Value, ToolError> {
    let repo = open_repo_at(&ctx.repo_path)?;
    let classic = colocated::list_classic_unmerged_paths(&repo);
    let kinetic_enabled = is_kinetic_enabled(repo.common_dir());
    let mut kinetic_items = Vec::new();
    if kinetic_enabled
        && let Some(kstore) = KineticStore::open_readonly(repo.common_dir()).map_err(exec_err)?
    {
        let (_, view, dag) = load_view_and_dag_readonly(&repo, &kstore).map_err(exec_err)?;
        let rctx = build_revset_ctx(&repo, &kstore, &dag, &view);
        for oid in evaluate("conflicts()", &rctx).map_err(exec_err)? {
            if let Some(env) = kstore.get_envelope(&oid).map_err(exec_err)?
                && let Some(cid) = env.conflict_ref
            {
                let m = kstore.get_conflict_manifest(&cid).map_err(exec_err)?;
                let paths: Vec<Value> = m
                            .paths
                            .into_iter()
                            .map(|p| json!({"path": p.path, "kind": p.kind, "adds": p.expr.adds.len(), "removes": p.expr.removes.len()}))
                            .collect();
                kinetic_items.push(json!({
                    "commit_oid": oid.to_hex(), "change_uid": env.change_uid.to_base32(),
                    "conflict_id": cid, "paths": paths
                }));
            }
        }
    }
    Ok(json!({
        "ok": true, "kinetic_enabled": kinetic_enabled,
        "kinetic_conflicts": kinetic_items, "classic_index_conflicts": classic
    }))
}

pub(crate) fn query_revset(ctx: &McpContext, expr: &str) -> Result<Value, ToolError> {
    let repo = open_repo_at(&ctx.repo_path)?;
    if !is_kinetic_enabled(repo.common_dir()) {
        return Err(ToolError::Exec(
            "Kinetic mode is not enabled in this repository; run `arks kinetic enable` first"
                .into(),
        ));
    }
    let Some(kstore) = KineticStore::open_readonly(repo.common_dir()).map_err(exec_err)? else {
        return Err(ToolError::Exec("Kinetic store unavailable".into()));
    };
    let (_, view, dag) = load_view_and_dag_readonly(&repo, &kstore).map_err(exec_err)?;
    let rctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let oids = evaluate_revset_with_git_fallback(expr, &repo, &rctx)
        .map_err(|e| ToolError::Exec(e.to_string()))?;
    let mut matches = Vec::with_capacity(oids.len());
    for oid in oids {
        let env = kstore
            .get_or_synth_envelope(&repo, &oid)
            .map_err(exec_err)?;
        let summary = repo
            .get_object(&oid)
            .ok()
            .and_then(|r| Commit::decode(&r.payload).ok())
            .map(|c| commit_subject(&c.message))
            .unwrap_or_default();
        matches.push(json!({"oid": oid.to_hex(), "change_uid": env.change_uid.to_base32(), "summary": summary}));
    }
    Ok(json!({ "ok": true, "expr": expr, "count": matches.len(), "matches": matches }))
}

pub(crate) fn query_diff(
    ctx: &McpContext,
    from_rev: Option<&str>,
    to_rev: Option<&str>,
    path_arg: Option<&str>,
    ctx_lines: usize,
) -> Result<Value, ToolError> {
    let path_filter = match path_arg {
        Some(raw) => Some(validate_rel_segments(raw, true)?.join("/")),
        None => None,
    };
    let repo = open_repo_at(&ctx.repo_path)?;
    let base_blobs = match from_rev {
        Some(rev) => flatten_commit_blobs(&repo, &resolve_any_commit(&repo, rev)?)?,
        None => match repo.head_oid() {
            Ok(head) => flatten_commit_blobs(&repo, &head)?,
            Err(_) => BTreeMap::new(),
        },
    };
    let target_tree = match to_rev {
        Some(rev) => Some(flatten_commit_blobs(
            &repo,
            &resolve_any_commit(&repo, rev)?,
        )?),
        None => None,
    };
    let wt = if target_tree.is_none() {
        Some(repo_work_tree(&repo)?)
    } else {
        None
    };
    let mut paths: BTreeSet<String> = BTreeSet::new();
    if let Some(ref tt) = target_tree {
        paths.extend(base_blobs.keys().cloned());
        paths.extend(tt.keys().cloned());
    } else {
        if let Ok(st) = status_report::collect(&repo, Untracked::All) {
            paths.extend(st.staged.into_keys());
            paths.extend(st.unstaged.into_keys());
            paths.extend(st.untracked);
        }
        if from_rev.is_some() {
            paths.extend(base_blobs.keys().cloned());
        }
    }
    let (mut files_out, mut patch_buf, mut truncated) = (Vec::new(), Vec::new(), false);
    for p in paths {
        if let Some(f) = path_filter.as_deref()
            && p != f
            && !p.starts_with(&format!("{f}/"))
        {
            continue;
        }
        if let Some(ref tt) = target_tree
            && base_blobs.get(&p) == tt.get(&p)
        {
            continue;
        }
        let old_b = base_blobs
            .get(&p)
            .and_then(|o| repo.get_object(o).ok().map(|r| r.payload));
        let new_b = if let Some(ref tt) = target_tree {
            tt.get(&p)
                .and_then(|o| repo.get_object(o).ok().map(|r| r.payload))
        } else if let Some(ref wt_root) = wt {
            match resolve_confined_path(wt_root, &p, false) {
                Ok(abs) => match fs::symlink_metadata(&abs) {
                    Ok(m) if m.file_type().is_file() => fs::read(&abs).ok(),
                    _ => None,
                },
                Err(_) => None,
            }
        } else {
            None
        };
        if old_b == new_b {
            continue;
        }
        let status = match (old_b.is_some(), new_b.is_some()) {
            (false, true) => "A",
            (true, false) => "D",
            _ => "M",
        };
        let (ins, del, bin) = match stat_change(old_b.as_deref(), new_b.as_deref()) {
            StatChange::Lines(i, d) => (i, d, false),
            StatChange::Binary(_, _) => (0, 0, true),
        };
        files_out.push(json!({"path": p, "status": status, "insertions": ins, "deletions": del, "binary": bin}));
        if !truncated {
            let mut buf = Vec::new();
            write_file_patch_ctx(
                &mut buf,
                repo.object_format(),
                &p,
                old_b.as_deref(),
                new_b.as_deref(),
                ctx_lines,
            )
            .map_err(exec_err)?;
            if patch_buf.len() + buf.len() <= MAX_DIFF_PATCH_BYTES {
                patch_buf.extend_from_slice(&buf);
            } else {
                truncated = true;
            }
        }
    }
    Ok(json!({
        "ok": true, "from": from_rev.unwrap_or("HEAD"), "to": to_rev.unwrap_or("WORKTREE"),
        "files": files_out, "patch": String::from_utf8_lossy(&patch_buf), "truncated": truncated
    }))
}

pub(crate) fn query_lease_check(
    ctx: &McpContext,
    holder: &str,
    raw_paths: &[&str],
    change: Option<&str>,
) -> Result<Value, ToolError> {
    let mut paths = Vec::with_capacity(raw_paths.len());
    for p in raw_paths {
        let _ = validate_rel_segments(p, true)?;
        paths.push(validate_rel_prefix(p).map_err(|e| ToolError::PolicyDenied(e.to_string()))?);
    }
    let repo = open_repo_at(&ctx.repo_path)?;
    let store = IntentLeaseStore::open(repo.common_dir()).map_err(exec_err)?;
    let active = store.list_active();
    let (has_conflict, conflict) =
        match store.check_conflicts_at(holder, &paths, change, arks_lease::now_ms()) {
            Ok(()) => (false, Value::Null),
            Err(e) => (true, Value::String(e.to_string())),
        };
    Ok(json!({
        "ok": true, "holder": holder, "paths": paths, "change": change,
        "has_conflict": has_conflict, "conflict": conflict, "active_leases": active
    }))
}

pub(crate) fn query_lane_list(ctx: &McpContext) -> Result<Value, ToolError> {
    let repo = open_repo_at(&ctx.repo_path)?;
    let kinetic_enabled = is_kinetic_enabled(repo.common_dir());
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let head_oid = repo.head_oid().ok().map(|o| o.to_hex());
    let lanes = if kinetic_enabled {
        list_lanes(repo.common_dir()).map_err(exec_err)?
    } else {
        Vec::new()
    };
    Ok(json!({
        "ok": true,
        "kinetic_enabled": kinetic_enabled,
        "workspace_id": ws_id,
        "head_oid": head_oid,
        "count": lanes.len(),
        "lanes": lanes,
    }))
}

pub(crate) fn query_lane_status(ctx: &McpContext, lane: Option<&str>) -> Result<Value, ToolError> {
    let mut repo = open_repo_at(&ctx.repo_path)?;
    let kinetic_enabled = is_kinetic_enabled(repo.common_dir());
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let head_oid = repo.head_oid().ok().map(|o| o.to_hex());
    if !kinetic_enabled {
        return Ok(json!({
            "ok": true,
            "kinetic_enabled": false,
            "workspace_id": ws_id,
            "head_oid": head_oid,
            "lanes": [],
            "unassigned_files": [],
            "unassigned_hunks": [],
            "conflicts": [],
            "gitlink_changes": [],
        }));
    }
    let wt = repo_work_tree(&repo)?;
    let report = lane_status(&mut repo, &wt, lane).map_err(exec_err)?;
    let lanes = if let Some(target) = lane {
        report
            .lanes
            .into_iter()
            .filter(|entry| entry.lane.name == target)
            .collect()
    } else {
        report.lanes
    };
    Ok(json!({
        "ok": true,
        "kinetic_enabled": true,
        "workspace_id": ws_id,
        "head_oid": head_oid,
        "lanes": lanes,
        "unassigned_files": report.unassigned_files,
        "unassigned_hunks": report.unassigned_hunks,
        "conflicts": report.conflicts,
        "gitlink_changes": report.gitlink_changes,
    }))
}

pub(crate) fn query_op_log(ctx: &McpContext, limit: usize) -> Result<Value, ToolError> {
    let repo = open_repo_at(&ctx.repo_path)?;
    if !is_kinetic_enabled(repo.common_dir()) {
        return Ok(json!({
            "ok": true,
            "kinetic_enabled": false,
            "count": 0,
            "ops": [],
        }));
    }
    let Some(kstore) = KineticStore::open_readonly(repo.common_dir()).map_err(exec_err)? else {
        return Ok(json!({
            "ok": true,
            "kinetic_enabled": false,
            "count": 0,
            "ops": [],
        }));
    };
    let ops = kstore.journal().op_log(limit).map_err(exec_err)?;
    Ok(json!({
        "ok": true,
        "kinetic_enabled": true,
        "count": ops.len(),
        "ops": ops,
    }))
}

pub(crate) fn query_lease_list(
    ctx: &McpContext,
    holder_filter: Option<&str>,
) -> Result<Value, ToolError> {
    let repo = open_repo_at(&ctx.repo_path)?;
    let store = IntentLeaseStore::open(repo.common_dir()).map_err(exec_err)?;
    let leases: Vec<_> = store
        .list_active()
        .into_iter()
        .filter(|rec| holder_filter.is_none_or(|h| rec.holder == h))
        .collect();
    Ok(json!({
        "ok": true,
        "holder": holder_filter,
        "count": leases.len(),
        "leases": leases,
    }))
}

pub(crate) fn query_sandbox_list(ctx: &McpContext) -> Result<Value, ToolError> {
    let repo = open_repo_at(&ctx.repo_path)?;
    if !is_kinetic_enabled(repo.common_dir()) {
        return Ok(json!({
            "ok": true,
            "kinetic_enabled": false,
            "count": 0,
            "sandboxes": [],
        }));
    }
    let common_dir = repo.common_dir();
    let ws_root = workspaces_dir(common_dir);
    let records = list_workspace_records(common_dir).map_err(exec_err)?;
    let sandboxes: Vec<Value> = records
        .into_iter()
        .filter(|rec| {
            ws_root
                .join(format!("{}.sandbox", rec.workspace_id))
                .is_file()
                || rec.workspace_id.starts_with("sbx-")
        })
        .map(|rec| {
            json!({
                "id": rec.workspace_id,
                "tier": format!("{:?}", rec.tier).to_ascii_lowercase(),
                "base_commit_oid": rec.base_commit_oid,
                "commit_oid": rec.current_commit_oid,
                "root_path": rec.root_path,
                "profile": rec.profile,
                "pending_overlay_files": rec.in_memory.as_ref().map_or(0, |m| m.overlay.len()),
            })
        })
        .collect();
    Ok(json!({
        "ok": true,
        "kinetic_enabled": true,
        "count": sandboxes.len(),
        "sandboxes": sandboxes,
    }))
}

pub(crate) fn query_policy_show(ctx: &McpContext) -> Result<Value, ToolError> {
    let mut val = policy_show_value(&ctx.repo_path).map_err(|e| ToolError::Exec(e.to_string()))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), json!(true));
    }
    Ok(val)
}

const TOOL_SPECS: &[&str] = &[
    "arks_status|ro|Return repository/Kinetic status, HEAD, changes, conflicts, and leases.||",
    "arks_smartlog|ro|Return Kinetic DAG or commit graph entries.|revset:string,all:boolean,limit:integer|",
    "arks_revset|ro|Evaluate a Kinetic revset expression using arks-revset.|expr:string|expr",
    "arks_diff|ro|Compute unified diff and summary between HEAD/`from` and working tree/`to`.|from:string,to:string,path:string,context:integer|",
    "arks_conflict_list|ro|List active Kinetic algebraic and classic index conflicts.||",
    "arks_lease_check|ro|Check scoped intent lease conflicts for paths or a ChangeUid.|holder:string,paths:str_arr,path:string,change:string|",
    "arks_lane_list|ro|List Kinetic virtual lanes with applied worktree, base/head OIDs, ChangeUid, bookmarks, and owned paths.||",
    "arks_lane_status|ro|Inspect Kinetic virtual lane status including owned files/hunks, unassigned changes, conflicts, and HEAD.|lane:string|",
    "arks_op_log|ro|List recent Kinetic operation log entries (read-only).|limit:integer|",
    "arks_lease_list|ro|List active scoped intent leases, optionally filtered by holder.|holder:string|",
    "arks_sandbox_list|ro|List active ephemeral speculative sandboxes (read-only).||",
    "arks_policy_show|ro|Inspect active .arks/policy.toml workflow policy rules.||",
    "arks_draft|rw|Create a Kinetic draft revision with a stable ChangeUid (requires --allow-write).|message:string,base:string,intent:string,task:string,actor:string|",
    "arks_amend|rw|Amend the current `@` Kinetic change and restack descendants (requires --allow-write).|message:string,actor:string|",
    "arks_conflict_resolve|rw|Resolve conflicted path(s) via confined `content` or `side` (requires --allow-write).|path:string,content:string,side:side,rev:string,message:string|",
    "arks_sandbox_spawn|rw|Spawn a lightweight Kinetic in-memory sandbox workspace record (requires --allow-write).|name:string,profile:string,from:string|name",
    "arks_sandbox_write|rw|Write file content into a sandbox overlay or worktree (requires --allow-write).|name:string,path:string,content:string|name,path,content",
    "arks_sandbox_promote|rw|Validate and promote a Kinetic sandbox workspace record (requires --allow-write).|name:string,onto:string,actor:string|name",
    "arks_sandbox_discard|rw|Discard one or all ephemeral sandboxes and clean submodule keep-refs (requires --allow-write).|name:string,all:boolean|",
    "arks_lease_acquire|rw|Acquire a scoped intent lease on a path prefix or ChangeUid (requires --allow-write).|path:string,change:string,holder:string,ttl_secs:integer,intent:string|holder",
    "arks_lease_renew|rw|Renew TTL on an active scoped intent lease (requires --allow-write).|resource_id:string,path:string,change:string,holder:string,ttl_secs:integer|holder",
    "arks_lease_release|rw|Release an active scoped intent lease (requires --allow-write).|resource_id:string,path:string,change:string,holder:string|holder",
    "arks_undo|rw|Atomically undo the latest Kinetic operation(s) (requires --allow-write).|steps:integer,actor:string|",
];

/// Complete MCP tool catalog (all read and write tools).
#[allow(dead_code)]
pub fn tool_definitions() -> Value {
    tool_definitions_for_mode(true)
}

/// First argument name that the schema of tool `name` does not declare; `None`
/// when all are declared or the tool is unknown (the call reports that itself).
fn unknown_tool_argument(name: &str, arguments: &Map<String, Value>) -> Option<String> {
    let defs = tool_definitions();
    let props = defs
        .as_array()?
        .iter()
        .find(|t| t["name"].as_str() == Some(name))?["inputSchema"]["properties"]
        .as_object()?
        .clone();
    arguments.keys().find(|k| !props.contains_key(*k)).cloned()
}

/// MCP tool catalog filtered to read-only tools when `allow_write` is `false`.
pub fn tool_definitions_for_mode(allow_write: bool) -> Value {
    Value::Array(
        TOOL_SPECS
            .iter()
            .filter_map(|row| {
                let mut parts = row.split('|');
                let (name, mode, desc, fields, req) = (
                    parts.next()?,
                    parts.next()?,
                    parts.next()?,
                    parts.next()?,
                    parts.next()?,
                );
                if !allow_write && mode != "ro" {
                    return None;
                }
                let mut props = Map::new();
                for spec in fields.split(',').filter(|s| !s.is_empty()) {
                    if let Some((k, ty)) = spec.split_once(':') {
                        let v = match ty {
                            "str_arr" => json!({"type": "array", "items": {"type": "string"}}),
                            "side" => json!({"type": "string", "enum": ["ours", "theirs"]}),
                            other => json!({"type": other}),
                        };
                        props.insert(k.to_string(), v);
                    }
                }
                let mut schema = Map::new();
                schema.insert("type".into(), json!("object"));
                schema.insert("properties".into(), Value::Object(props));
                let required: Vec<&str> = req.split(',').filter(|s| !s.is_empty()).collect();
                if !required.is_empty() {
                    schema.insert("required".into(), json!(required));
                }
                schema.insert("additionalProperties".into(), json!(false));
                Some(json!({
                    "name": name, "description": desc, "inputSchema": Value::Object(schema),
                    "annotations": { "readOnlyHint": mode == "ro" }
                }))
            })
            .collect(),
    )
}
