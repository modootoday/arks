//! Zero-Node 3-Way `K-Merge` Conflict Resolution UI (`GET /conflicts`) and JSON API
//! (`/api/v1/kinetic/conflicts`, `/api/v1/kinetic/conflicts/resolve`).
//!
//! Strict-CSP (`default-src 'self'; script-src 'self'`), zero inline `<script>`,
//! zero inline `style="..."`, OD-1 read-only safety on classic repositories, and
//! atomic `RefUpdateGate` branch advancement on resolution.

use super::auth_api::{
    corrupt_store_json_response, enforce_read_visibility, enforce_write_rbac, json_response,
    pusher_from_http,
};
use super::kinetic_api::resolve_kinetic_actor;
use super::stacks::extract_kinetic_api_subpath;
use super::store::{ForgeStore, now_unix, parse_form_urlencoded};
use super::{RepoContext, html_escape, render_page_ext};
use crate::http::{HttpRequest, HttpResponse};
use crate::ref_gate::{
    GateReject, GatedRefUpdate, acquire_repo_ref_lock,
    apply_gated_ref_update_locked_interactive_opts,
    check_non_bare_deny_current_branch_with_default, enforce_branch_rules_and_policy,
};
use crate::web::core::assets::core_asset_url;
use crate::web::ui::shell::RepoTab;
use arks_kinetic::{
    ConflictExpr, ConflictManifest, EntryTerm, KineticCommitSpec, KineticStore, MutationCause,
    MutationEdge, OverlayEdit, PathConflict, RefState, SameChangePolicy, apply_overlay_to_tree,
    lookup_tree_path, merge_text_three_way,
};
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Write as _};
use std::time::{SystemTime, UNIX_EPOCH};

/// Embedded Zero-Node strict-CSP 3-way conflict resolver client (`include_bytes!`).
pub const CONFLICT_RESOLVER_JS: &[u8] = include_bytes!("../assets/conflict_resolver.js");

type ApiErr = (u16, String);

/// Single unresolved algebraic path conflict exposed to the Web UI and JSON API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictItemDto {
    pub commit_oid: String,
    pub change_uid: String,
    pub path: String,
    pub kind: String,
    pub base: String,
    pub ours: String,
    pub theirs: String,
    pub markers: String,
}

/// Request body for `POST /api/v1/kinetic/conflicts/resolve`.
#[derive(Debug, Clone, Deserialize)]
pub struct ConflictResolveRequest {
    pub commit_oid: String,
    pub path: String,
    pub strategy: String,
    #[serde(default)]
    pub custom_content: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub target_branch: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
}

fn err(code: u16, msg: impl Into<String>) -> ApiErr {
    (code, msg.into())
}

fn e500(e: impl Display) -> ApiErr {
    (500, e.to_string())
}

fn gate_err(r: GateReject) -> ApiErr {
    (r.http_status(), r.message().to_string())
}

fn validate_safe_conflict_path(raw: &str) -> Result<String, ApiErr> {
    let bad = raw.is_empty()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains(['\\', ':'])
        || raw.contains("..")
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f);
    if bad {
        return Err(err(400, format!("invalid conflict path `{raw}`")));
    }
    let segs: Vec<&str> = raw.split('/').collect();
    if segs
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == ".." || s.eq_ignore_ascii_case(".git"))
    {
        return Err(err(400, format!("unsafe conflict path `{raw}`")));
    }
    Ok(segs.join("/"))
}

fn validate_target_branch(raw: &str) -> Result<String, ApiErr> {
    let short = raw.trim().strip_prefix("refs/heads/").unwrap_or(raw.trim());
    let bad = short.is_empty()
        || short.starts_with('/')
        || short.ends_with('/')
        || short.starts_with("refs/")
        || ["..", "\\", "@{"].iter().any(|s| short.contains(s))
        || short.bytes().any(|b| b <= 0x20 || b == 0x7f);
    if bad {
        Err(err(400, format!("invalid target branch `{raw}`")))
    } else {
        Ok(format!("refs/heads/{short}"))
    }
}

fn is_binary(b: &[u8]) -> bool {
    b[..b.len().min(8000)].contains(&0) || std::str::from_utf8(b).is_err()
}

fn read_term(repo: &Repository, term: Option<&Option<EntryTerm>>) -> Option<Vec<u8>> {
    let raw = repo
        .get_object(&Oid::from_hex(&term?.as_ref()?.oid).ok()?)
        .ok()?;
    (raw.kind == ObjectKind::Blob).then_some(raw.payload)
}

fn short(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn preview(bytes: Option<&[u8]>, term: Option<&Option<EntryTerm>>) -> String {
    let Some(data) = bytes else {
        return String::new();
    };
    if is_binary(data) {
        let s = term
            .and_then(|o| o.as_ref())
            .map_or("binary", |e| short(&e.oid, 12));
        format!("[binary blob {s} ({} bytes)]", data.len())
    } else {
        String::from_utf8_lossy(data).into_owned()
    }
}

fn read_markers(
    repo: &Repository,
    commit: &Commit,
    path: &str,
    sides: [Option<&[u8]>; 3],
) -> String {
    if let Ok(Some((_, oid))) = lookup_tree_path(repo, repo.oid_kind(), commit.tree, path)
        && let Ok(raw) = repo.get_object(&oid)
        && raw.kind == ObjectKind::Blob
        && !is_binary(&raw.payload)
    {
        return String::from_utf8_lossy(&raw.payload).into_owned();
    }
    let [b, o, t] = sides.map(|s| s.unwrap_or(&[]));
    if is_binary(b) || is_binary(o) || is_binary(t) {
        String::new()
    } else {
        String::from_utf8_lossy(&merge_text_three_way(b, o, t).bytes).into_owned()
    }
}

fn append_commit_conflicts(
    repo: &Repository,
    ks: &KineticStore,
    hex: &str,
    out: &mut Vec<ConflictItemDto>,
) -> Option<()> {
    let oid = Oid::from_hex(hex).ok()?;
    let env = ks.get_envelope(&oid).ok()??;
    let manifest = ks
        .get_conflict_manifest(env.conflict_ref.as_deref()?)
        .ok()?;
    let raw_c = repo.get_object(&oid).ok()?;
    if raw_c.kind != ObjectKind::Commit {
        return None;
    }
    let commit = Commit::decode(&raw_c.payload).ok()?;
    let uid = env.change_uid.to_base32();
    for pc in &manifest.paths {
        let terms = [
            pc.expr.removes.first(),
            pc.expr.adds.first(),
            pc.expr.adds.get(1),
        ];
        let blobs = terms.map(|t| read_term(repo, t));
        let slices = [
            blobs[0].as_deref(),
            blobs[1].as_deref(),
            blobs[2].as_deref(),
        ];
        out.push(ConflictItemDto {
            commit_oid: hex.to_string(),
            change_uid: uid.clone(),
            path: pc.path.clone(),
            kind: pc.kind.clone(),
            base: preview(slices[0], terms[0]),
            ours: preview(slices[1], terms[1]),
            theirs: preview(slices[2], terms[2]),
            markers: read_markers(repo, &commit, &pc.path, slices),
        });
    }
    Some(())
}

fn collect_active_conflicts(
    repo: &Repository,
    oid_filter: Option<&str>,
) -> Result<(bool, Vec<ConflictItemDto>), ApiErr> {
    let Some(ks) = KineticStore::open_readonly(repo.common_dir()).map_err(e500)? else {
        return Ok((false, Vec::new()));
    };
    let mut candidates = BTreeSet::new();
    if let Some(raw) = oid_filter.map(str::trim).filter(|s| !s.is_empty()) {
        let oid = Oid::from_hex(raw).map_err(|_| err(400, format!("invalid oid `{raw}`")))?;
        if repo.get_object(&oid).is_err() {
            return Err(err(404, format!("commit `{raw}` not found")));
        }
        candidates.insert(oid.to_hex());
    } else {
        let (_, view) = ks.journal().current_view().unwrap_or_default();
        candidates.extend(view.visible_heads.iter().cloned());
        candidates.extend(
            view.refs
                .values()
                .flat_map(|s| s.targets())
                .map(String::from),
        );
        candidates.extend(view.workspaces.values().map(|w| w.commit_oid.clone()));
        candidates.extend(view.change_index.values().flatten().cloned());
        if let Ok(live) = repo.refs().list_refs("refs/heads/") {
            candidates.extend(live.into_iter().map(|(_, o)| o.to_hex()));
        }
        if let Ok(head) = repo.refs().resolve("HEAD") {
            candidates.insert(head.to_hex());
        }
    }
    let mut out = Vec::new();
    for hex in &candidates {
        let _ = append_commit_conflicts(repo, &ks, hex, &mut out);
    }
    Ok((true, out))
}

fn overlay_for_strategy(
    repo: &Repository,
    pc: &PathConflict,
    strategy: &str,
    custom: Option<String>,
) -> Result<OverlayEdit, ApiErr> {
    let s = pc.expr.simplified(SameChangePolicy::Accept);
    let pick = |opt: Option<&Option<EntryTerm>>, lbl: &str| -> Result<OverlayEdit, ApiErr> {
        let side = opt.ok_or_else(|| err(400, format!("conflict has no `{lbl}` side")))?;
        let collapsed = ConflictExpr::resolved(side.clone());
        let Some(target) = collapsed.as_resolved() else {
            return Err(err(500, "failed to collapse conflict lattice term"));
        };
        let Some(term) = target else {
            return Ok(OverlayEdit::Delete);
        };
        let oid = Oid::from_hex(&term.oid).map_err(e500)?;
        let raw = repo.get_object(&oid).map_err(e500)?;
        if raw.kind != ObjectKind::Blob {
            return Err(err(400, format!("cannot resolve non-blob `{lbl}`")));
        }
        Ok(OverlayEdit::Put {
            mode: term.mode.clone(),
            bytes: raw.payload,
        })
    };
    let (a, r) = (&pc.expr.adds, &pc.expr.removes);
    match strategy {
        "ours" => pick(s.adds.first().or_else(|| a.first()), "ours"),
        "theirs" => pick(
            s.adds.get(1).or_else(|| a.get(1)).or_else(|| a.last()),
            "theirs",
        ),
        "base" => pick(s.removes.first().or_else(|| r.first()), "base"),
        "custom" => {
            let text = custom.ok_or_else(|| err(400, "custom_content required for 'custom'"))?;
            let mode = a
                .iter()
                .flatten()
                .map(|t| t.mode.as_str())
                .find(|m| matches!(*m, "100644" | "100755" | "120000"))
                .unwrap_or("100644")
                .to_string();
            Ok(OverlayEdit::Put {
                mode,
                bytes: text.into_bytes(),
            })
        }
        other => Err(err(400, format!("invalid strategy `{other}`"))),
    }
}

fn execute_resolve(
    repo: &mut Repository,
    fstore: &ForgeStore,
    req: &HttpRequest,
    parsed: ConflictResolveRequest,
) -> Result<Value, ApiErr> {
    let safe_path = validate_safe_conflict_path(&parsed.path)?;
    let strategy = parsed.strategy.trim().to_ascii_lowercase();
    if !matches!(strategy.as_str(), "ours" | "theirs" | "base" | "custom") {
        return Err(err(400, format!("invalid strategy `{strategy}`")));
    }
    let commit_oid = Oid::from_hex(parsed.commit_oid.trim())
        .map_err(|_| err(400, format!("invalid commit_oid `{}`", parsed.commit_oid)))?;
    let explicit_ref = parsed
        .target_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_target_branch)
        .transpose()?;

    let Some(ro) = KineticStore::open_readonly(repo.common_dir()).map_err(e500)? else {
        return Err(err(404, "no active Kinetic conflicts in this repository"));
    };
    let orig_env = ro
        .get_envelope(&commit_oid)
        .map_err(e500)?
        .ok_or_else(|| err(404, "no Kinetic envelope"))?;
    let cid = orig_env
        .conflict_ref
        .as_deref()
        .ok_or_else(|| err(404, "no active conflicts"))?;
    let manifest = ro.get_conflict_manifest(cid).map_err(e500)?;
    let target_pc = manifest
        .paths
        .iter()
        .find(|p| p.path == safe_path)
        .ok_or_else(|| err(404, format!("path `{safe_path}` is not conflicted")))?
        .clone();

    let guard = acquire_repo_ref_lock(repo.common_dir()).map_err(|e| err(503, e))?;
    let kstore = KineticStore::open(repo.common_dir()).map_err(e500)?;
    let raw_c = repo
        .get_object(&commit_oid)
        .map_err(|_| err(404, "commit not found"))?;
    if raw_c.kind != ObjectKind::Commit {
        return Err(err(400, "target object is not a commit"));
    }
    let orig_commit = Commit::decode(&raw_c.payload).map_err(e500)?;

    let custom = parsed.custom_content.or(parsed.content);
    let edit = overlay_for_strategy(repo, &target_pc, &strategy, custom)?;
    let old_hex = commit_oid.to_hex();
    if let Some(rname) = explicit_ref.as_deref()
        && repo.refs().resolve(rname).ok() != Some(commit_oid)
    {
        return Err(err(
            409,
            format!(
                "target branch `{rname}` does not point to `{old_hex}` (concurrent update or mismatch)"
            ),
        ));
    }
    let overlay = BTreeMap::from([(safe_path.clone(), edit)]);
    let (fmt, kind) = (repo.object_format(), repo.oid_kind());
    let new_tree =
        apply_overlay_to_tree(repo, fmt, kind, orig_commit.tree, &overlay).map_err(e500)?;

    let rem_paths: Vec<PathConflict> = manifest
        .paths
        .into_iter()
        .filter(|p| p.path != safe_path)
        .collect();
    let remaining = rem_paths.len();
    let next_manifest = (!rem_paths.is_empty()).then_some(ConflictManifest {
        root_tree_expr: manifest.root_tree_expr,
        paths: rem_paths,
    });

    let actor = resolve_kinetic_actor(fstore, req, parsed.actor.as_deref(), "web-ui");
    let pusher = pusher_from_http(fstore, req);
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let mut preds = orig_env.predecessors.clone();
    preds.push(MutationEdge {
        old_commit_oid: old_hex.clone(),
        cause: MutationCause::Resolve,
        timestamp_ms: ts_ms,
        actor: actor.clone(),
    });
    let mut committer = orig_commit.committer.clone();
    committer.timestamp = now_unix().max(committer.timestamp);

    let spec = KineticCommitSpec {
        tree_oid: new_tree,
        parents: orig_commit.parents,
        author: orig_commit.author,
        committer,
        message: orig_commit.message,
        change_uid: orig_env.change_uid,
        predecessors: preds,
        conflict_manifest: next_manifest,
        provenance: orig_env.provenance,
        visibility: orig_env.visibility,
        emit_change_id_trailer: true,
    };
    let (new_oid, new_env) = kstore.create_kinetic_commit(repo, spec).map_err(e500)?;
    let _ = kstore.pin_gc_keep_ref(repo, &commit_oid);
    let _ = kstore.pin_gc_keep_ref(repo, &new_oid);

    let new_hex = new_oid.to_hex();
    let uid_str = new_env.change_uid.to_base32();
    let (heads, mut view) = kstore.journal().current_view().map_err(e500)?;
    view.record_change_commit(&uid_str, &new_hex, Some(&old_hex));

    let mut refs_to_move: BTreeSet<String> = explicit_ref.into_iter().collect();
    for (rname, st) in &view.refs {
        if rname.starts_with("refs/heads/")
            && matches!(st, RefState::Resolved(t) if t == &old_hex)
            && repo.refs().resolve(rname).ok() == Some(commit_oid)
        {
            refs_to_move.insert(rname.clone());
        }
    }
    let updates: Vec<GatedRefUpdate> = refs_to_move
        .into_iter()
        .map(|refname| GatedRefUpdate {
            old_oid: Some(commit_oid),
            refname,
            new_oid: Some(new_oid),
            allow_non_ff: true,
            pusher: pusher.clone(),
            allow_internal_arks_ref: false,
            trigger_ci: true,
        })
        .collect();
    for upd in &updates {
        enforce_branch_rules_and_policy(repo, upd).map_err(gate_err)?;
        let nref = upd.new_oid.as_ref();
        check_non_bare_deny_current_branch_with_default(repo, &upd.refname, nref, true)
            .map_err(gate_err)?;
    }
    for upd in &updates {
        apply_gated_ref_update_locked_interactive_opts(repo, upd, &guard, false)
            .map_err(gate_err)?;
        view.refs
            .insert(upd.refname.clone(), RefState::Resolved(new_hex.clone()));
    }
    for ws in view.workspaces.values_mut() {
        if ws.commit_oid == old_hex {
            ws.commit_oid = new_hex.clone();
        }
    }

    let cmd = ["arks", "ui", "resolve", &safe_path]
        .map(String::from)
        .to_vec();
    let desc = format!(
        "ui resolve {safe_path} ({strategy}) -> {}",
        short(&new_hex, 8)
    );
    let op_id = kstore
        .journal()
        .commit_op(heads, &view, &actor, "web-ui", cmd, desc)
        .map_err(e500)?
        .op_id;

    Ok(json!({
        "ok": true, "resolved_path": safe_path, "strategy": strategy,
        "old_commit_oid": old_hex, "new_commit_oid": new_hex,
        "change_uid": uid_str, "remaining_conflicts": remaining, "op_id": op_id,
    }))
}

/// Dispatch `GET /api/v1/kinetic/conflicts` and `POST /api/v1/kinetic/conflicts/resolve`
/// (including `/api/v1/repos/{owner}/{repo}/kinetic/conflicts*`).
pub fn handle_conflict_api(
    repo: &mut Repository,
    _ctx: &RepoContext,
    req: &HttpRequest,
) -> Option<HttpResponse> {
    let sub = extract_kinetic_api_subpath(&req.path)?;
    if sub != "conflicts" && sub != "conflicts/resolve" {
        return None;
    }
    let fstore = ForgeStore::load_shared(repo.common_dir());
    if fstore.corrupt {
        return Some(corrupt_store_json_response());
    }
    if let Err(denied) = enforce_read_visibility(&fstore, req) {
        return Some(denied);
    }
    let res: Result<HttpResponse, ApiErr> = match (req.method.as_str(), sub) {
        ("GET" | "HEAD", "conflicts") => {
            let q = parse_form_urlencoded(req.query.as_bytes());
            let oid = q.get("oid").map(|s| s.trim()).filter(|s| !s.is_empty());
            collect_active_conflicts(repo, oid).map(|(enabled, conflicts)| {
                let mut r = json_response(
                    200,
                    &json!({"ok": true, "kinetic_enabled": enabled, "count": conflicts.len(), "conflicts": conflicts}),
                );
                if req.method == "HEAD" {
                    r.body.clear();
                }
                r
            })
        }
        ("POST", "conflicts/resolve") => {
            if let Err(denied) = enforce_write_rbac(&fstore, req) {
                return Some(denied);
            }
            if fstore.archived {
                Err(err(403, "Repository is archived (read-only)"))
            } else {
                serde_json::from_slice::<ConflictResolveRequest>(&req.body)
                    .map_err(|e| err(400, format!("invalid JSON: {e}")))
                    .and_then(|p| execute_resolve(repo, &fstore, req, p))
                    .map(|v| json_response(200, &v))
            }
        }
        _ => Err(err(405, "method not allowed")),
    };
    Some(res.unwrap_or_else(|(st, msg)| json_response(st, &json!({"ok": false, "error": msg}))))
}

/// Render strict-CSP SSR page `GET /conflicts` (3-Way `K-Merge` Conflict Resolver).
pub fn render_conflicts_page(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let esc_m = html_escape(m);
    let csrf = ctx.csrf_hidden();
    let (_, conflicts) = collect_active_conflicts(repo, None).unwrap_or((false, Vec::new()));

    let mut list_html = String::new();
    for item in &conflicts {
        let _ = write!(
            &mut list_html,
            "<div class=\"kg-dnd-row\" data-commit-oid=\"{}\" data-path=\"{}\">\
             <span class=\"kg-pill kg-pill-conflict\">{}</span>\
             <code class=\"kg-uid\">k-{}</code><code class=\"kg-oid\">{}</code>\
             <span class=\"kg-subject\">{}</span></div>",
            html_escape(&item.commit_oid),
            html_escape(&item.path),
            html_escape(&item.kind),
            html_escape(short(&item.change_uid, 8)),
            html_escape(short(&item.commit_oid, 8)),
            html_escape(&item.path),
        );
    }
    if list_html.is_empty() {
        list_html.push_str("<div class=\"kg-empty\">0 active algebraic conflicts.</div>");
    }
    let (meta, base, ours, theirs, markers) = match conflicts.first() {
        Some(f) => (
            format!(
                "{} · {} · k-{} · {}",
                f.path,
                short(&f.commit_oid, 10),
                short(&f.change_uid, 8),
                f.kind
            ),
            f.base.as_str(),
            f.ours.as_str(),
            f.theirs.as_str(),
            f.markers.as_str(),
        ),
        None => ("No active conflict selected.".into(), "", "", "", ""),
    };

    let body = format!(
        "<div id=\"conflict-resolver-root\" data-api-prefix=\"{esc_m}\">{csrf}\
         <div class=\"toolbar u-flex u-between u-items-center\">\
           <div><strong>3-Way K-Merge Conflict Resolver</strong> <span class=\"muted\">{} active conflict(s)</span></div>\
           <div class=\"u-flex u-gap-2\"><a class=\"btn\" href=\"{esc_m}/graph\">Kinetic Graph</a>\
             <a class=\"btn\" href=\"{esc_m}/stacks\">Stacks</a>\
             <button type=\"button\" id=\"btn-conflicts-refresh\" class=\"btn\">Refresh</button></div></div>\
         <div id=\"conflict-status-banner\" class=\"kg-banner kg-banner-ok\">\
           Zero-Node 3-way K-Merge conflict resolver ready (strict CSP: script-src 'self').</div>\
         <div class=\"card u-mb-35\"><div class=\"card-header\"><strong>Active Algebraic Conflicts</strong></div>\
           <div class=\"card-body u-stack u-gap-2\" id=\"conflict-list\">{list_html}</div></div>\
         <div class=\"card\"><div class=\"card-header u-flex u-between u-items-center u-wrap u-gap-2\">\
             <strong id=\"conflict-active-meta\">{}</strong>\
             <div class=\"u-flex u-gap-2 u-wrap\">\
               <button type=\"button\" id=\"btn-resolve-ours\" class=\"btn\">Accept Ours</button>\
               <button type=\"button\" id=\"btn-resolve-theirs\" class=\"btn\">Accept Theirs</button>\
               <button type=\"button\" id=\"btn-resolve-base\" class=\"btn\">Accept Base</button>\
               <button type=\"button\" id=\"btn-resolve-custom\" class=\"btn btn-primary\">Apply Custom</button>\
             </div></div>\
           <div class=\"card-body u-stack u-gap-3\">\
             <div class=\"u-flex u-gap-3 u-wrap\">\
               <div class=\"u-grow u-min-w-md\"><div class=\"muted u-mb-1\"><strong>Base</strong></div><pre class=\"kg-diff-pre\" id=\"conflict-pane-base\">{}</pre></div>\
               <div class=\"u-grow u-min-w-md\"><div class=\"muted u-mb-1\"><strong>Ours</strong></div><pre class=\"kg-diff-pre\" id=\"conflict-pane-ours\">{}</pre></div>\
               <div class=\"u-grow u-min-w-md\"><div class=\"muted u-mb-1\"><strong>Theirs</strong></div><pre class=\"kg-diff-pre\" id=\"conflict-pane-theirs\">{}</pre></div></div>\
             <div class=\"u-stack u-gap-2\"><label for=\"conflict-resolved-input\" class=\"muted\"><strong>Resolved</strong></label>\
               <textarea id=\"conflict-resolved-input\" class=\"input mono\" rows=\"12\">{}</textarea>\
               <div class=\"u-flex u-gap-2 u-items-center u-wrap\"><label for=\"conflict-target-branch\" class=\"muted\">Target branch:</label>\
                 <input id=\"conflict-target-branch\" class=\"input mono u-w-md\" type=\"text\" placeholder=\"main\" /></div></div></div></div></div>",
        conflicts.len(),
        html_escape(&meta),
        html_escape(base),
        html_escape(ours),
        html_escape(theirs),
        html_escape(markers),
    );
    let css = format!("{m}{}", core_asset_url("/assets/kinetic_graph.css"));
    let js = format!("{m}{}", core_asset_url("/assets/conflict_resolver.js"));
    let title = format!("Conflicts — {}", ctx.name);
    render_page_ext(
        200,
        ctx,
        RepoTab::Custom("Conflicts"),
        &title,
        &body,
        &[&css],
        &[&js],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_kinetic::{
        ChangeUid, ResolverRegistry, Visibility, is_kinetic_enabled, merge_trees_algebraic,
    };
    use arks_object::{RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_store::ObjectStore as _;

    fn make_ctx(name: &str, oid: Oid) -> RepoContext {
        RepoContext {
            name: name.into(),
            description: String::new(),
            default_branch: "main".into(),
            branches: vec![("main".into(), oid)],
            tags: Vec::new(),
            clone_url: "http://127.0.0.1/".into(),
            has_lfs: false,
            mount: crate::web::core::ctx::MountPrefix::root(),
            session: None,
            csrf_override: None,
            htmx: crate::web::core::ctx::HtmxInfo::default(),
            store: None,
        }
    }

    fn write_tree(repo: &mut Repository, name: &str, data: &[u8]) -> Oid {
        let fmt = repo.object_format();
        let b = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, data.to_vec()))
            .unwrap();
        let t = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: name.into(),
            oid: b,
        }])
        .unwrap();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Tree, t.encode().unwrap()))
            .unwrap()
    }

    fn sig() -> Signature {
        Signature {
            name: "dev".into(),
            email: "dev-local".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        }
    }

    fn seed_conflicted_repo(file: &str) -> (tempfile::TempDir, Repository, Oid, ChangeUid) {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "conf", "Conf").unwrap();
        let mut repo = Repository::open(&bare).unwrap();
        let expr = ConflictExpr::three_way(
            Some(write_tree(&mut repo, file, b"line1\nbase-val\n")),
            Some(write_tree(&mut repo, file, b"line1\nours-val\n")),
            Some(write_tree(&mut repo, file, b"line1\ntheirs-val\n")),
        );
        let fmt = repo.object_format();
        let reg = ResolverRegistry::default();
        let out =
            merge_trees_algebraic(repo.store_mut(), fmt, &expr, SameChangePolicy::Accept, &reg)
                .unwrap();
        let ks = KineticStore::open(repo.common_dir()).unwrap();
        let uid = ChangeUid::generate();
        let spec = KineticCommitSpec {
            tree_oid: out.git_tree_oid,
            parents: Vec::new(),
            author: sig(),
            committer: sig(),
            message: "conflicted\n".into(),
            change_uid: uid,
            predecessors: Vec::new(),
            conflict_manifest: out.conflict_manifest,
            provenance: None,
            visibility: Visibility::Draft,
            emit_change_id_trailer: true,
        };
        let (oid, _) = ks.create_kinetic_commit(&mut repo, spec).unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &oid, None)
            .unwrap();
        let (heads, mut view) = ks.journal().current_view().unwrap();
        view.record_change_commit(&uid.to_base32(), &oid.to_hex(), None);
        view.refs
            .insert("refs/heads/main".into(), RefState::Resolved(oid.to_hex()));
        ks.journal()
            .commit_op(heads, &view, "dev", "default", vec![], "seed")
            .unwrap();
        (dir, repo, oid, uid)
    }

    fn api(repo: &mut Repository, ctx: &RepoContext, body: Option<Value>) -> (u16, Value) {
        let req = match body {
            Some(v) => HttpRequest::new(
                "POST",
                "/api/v1/kinetic/conflicts/resolve",
                "",
                serde_json::to_vec(&v).unwrap(),
            ),
            None => HttpRequest::new("GET", "/api/v1/kinetic/conflicts", "", vec![]),
        };
        let r = handle_conflict_api(repo, ctx, &req).unwrap();
        (
            r.status,
            serde_json::from_slice(&r.body).unwrap_or(Value::Null),
        )
    }

    #[test]
    fn get_and_resolve_conflicts_via_ours_theirs_base_and_custom() {
        let cases = [
            ("ours", None, "line1\nours-val\n"),
            ("theirs", None, "line1\ntheirs-val\n"),
            ("base", None, "line1\nbase-val\n"),
            ("custom", Some("line1\ncustom\n"), "line1\ncustom\n"),
        ];
        for (strat, custom, want) in cases {
            let (_d, mut repo, oid, uid) = seed_conflicted_repo("app.txt");
            let ctx = make_ctx("conf", oid);
            let (st, gv) = api(&mut repo, &ctx, None);
            assert_eq!(
                (st, gv["ok"].as_bool(), gv["count"].as_u64()),
                (200, Some(true), Some(1))
            );
            let c0 = &gv["conflicts"][0];
            assert_eq!(c0["base"], "line1\nbase-val\n");
            assert_eq!(c0["ours"], "line1\nours-val\n");
            assert_eq!(c0["theirs"], "line1\ntheirs-val\n");
            assert!(c0["markers"].as_str().unwrap().contains("<<<<<<<"));

            let mut body = json!({
                "commit_oid": oid.to_hex(), "path": "app.txt",
                "strategy": strat, "target_branch": "main",
            });
            if let Some(txt) = custom {
                body["custom_content"] = json!(txt);
            }
            let (pst, pv) = api(&mut repo, &ctx, Some(body));
            assert_eq!(
                (
                    pst,
                    pv["resolved_path"].as_str(),
                    pv["remaining_conflicts"].as_u64()
                ),
                (200, Some("app.txt"), Some(0))
            );
            let new_oid = Oid::from_hex(pv["new_commit_oid"].as_str().unwrap()).unwrap();
            let c = Commit::decode(&repo.get_object(&new_oid).unwrap().payload).unwrap();
            let (_, b) = lookup_tree_path(&repo, repo.oid_kind(), c.tree, "app.txt")
                .unwrap()
                .unwrap();
            assert_eq!(
                String::from_utf8(repo.get_object(&b).unwrap().payload).unwrap(),
                want
            );
            assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), new_oid);
            let ks = KineticStore::open_readonly(repo.common_dir())
                .unwrap()
                .unwrap();
            let env = ks.get_envelope(&new_oid).unwrap().unwrap();
            assert_eq!((env.change_uid, env.has_conflicts()), (uid, false));
            assert!(
                env.predecessors
                    .iter()
                    .any(|e| e.cause == MutationCause::Resolve)
            );
        }
    }

    #[test]
    fn path_traversal_rejected_and_archived_repo_returns_403() {
        let (_d, mut repo, oid, _) = seed_conflicted_repo("app.txt");
        let ctx = make_ctx("conf", oid);
        for bad in ["../escape", "/etc/passwd", "a\\b", "c:evil", ".git/config"] {
            let b = json!({"commit_oid": oid.to_hex(), "path": bad, "strategy": "ours"});
            assert_eq!(api(&mut repo, &ctx, Some(b)).0, 400);
        }
        {
            let mut st = ForgeStore::lock_mut(repo.common_dir());
            st.archived = true;
            st.commit().unwrap();
        }
        let b = json!({"commit_oid": oid.to_hex(), "path": "app.txt", "strategy": "ours"});
        assert_eq!(api(&mut repo, &ctx, Some(b)).0, 403);
    }

    #[test]
    fn classic_repo_od1_zero_sidecar_and_ssr_xss_csp_safety() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "classic", "Classic").unwrap();
        let mut repo = Repository::open(&bare).unwrap();
        let c = Commit {
            tree: write_tree(&mut repo, "README.md", b"hello\n"),
            parents: Vec::new(),
            author: sig(),
            committer: sig(),
            gpgsig: None,
            message: "seed\n".into(),
        };
        let fmt = repo.object_format();
        let raw = RawObject::new(ObjectKind::Commit, c.encode().unwrap());
        let oid = repo.store_mut().put(fmt, &raw).unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &oid, None)
            .unwrap();

        let ctx = make_ctx("<script>alert(1)</script>", oid);
        let (st, v) = api(&mut repo, &ctx, None);
        assert_eq!(
            (st, v["kinetic_enabled"].as_bool(), v["count"].as_u64()),
            (200, Some(false), Some(0))
        );

        let html = String::from_utf8(render_conflicts_page(&repo, &ctx).body).unwrap();
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("style=\""), "zero inline style attributes");
        for n in [
            "Accept Ours",
            "Accept Theirs",
            "Accept Base",
            "Apply Custom",
            "conflict_resolver",
        ] {
            assert!(html.contains(n));
        }
        for seg in html.split("<script").skip(1) {
            let end = seg.find('>').unwrap_or(seg.len());
            assert!(seg[..end].contains("src="), "inline <script> forbidden");
        }
        assert!(!is_kinetic_enabled(repo.common_dir()));
        assert!(!repo.common_dir().join("arks").join("kinetic").exists());
    }

    #[test]
    fn target_branch_mismatch_returns_409_without_overwriting_and_short_is_utf8_safe() {
        assert_eq!(short("\u{00e9}\u{2603}\u{1f980}abc", 2), "\u{00e9}\u{2603}");
        assert_eq!(short("\u{00e9}\u{2603}", 10), "\u{00e9}\u{2603}");
        assert_eq!(short("abcdef", 0), "");

        let (_d, mut repo, oid, _) = seed_conflicted_repo("app.txt");
        let other_commit = Commit {
            tree: write_tree(&mut repo, "other.txt", b"safe\n"),
            parents: Vec::new(),
            author: sig(),
            committer: sig(),
            gpgsig: None,
            message: "other\n".into(),
        };
        let fmt = repo.object_format();
        let other_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Commit, other_commit.encode().unwrap()),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/other", &other_oid, None)
            .unwrap();

        let ctx = make_ctx("conf", oid);
        let body = json!({
            "commit_oid": oid.to_hex(),
            "path": "app.txt",
            "strategy": "ours",
            "target_branch": "other",
        });
        let (st, v) = api(&mut repo, &ctx, Some(body));
        assert_eq!((st, v["ok"].as_bool()), (409, Some(false)));
        assert_eq!(repo.refs().resolve("refs/heads/other").unwrap(), other_oid);
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), oid);

        let missing = json!({
            "commit_oid": oid.to_hex(),
            "path": "app.txt",
            "strategy": "ours",
            "target_branch": "nonexistent",
        });
        assert_eq!(api(&mut repo, &ctx, Some(missing)).0, 409);
        assert!(repo.refs().resolve("refs/heads/nonexistent").is_err());

        let valid = json!({
            "commit_oid": oid.to_hex(),
            "path": "app.txt",
            "strategy": "ours",
            "target_branch": "main",
        });
        let (st1, v1) = api(&mut repo, &ctx, Some(valid.clone()));
        assert_eq!(st1, 200);
        let resolved_oid = Oid::from_hex(v1["new_commit_oid"].as_str().unwrap()).unwrap();
        assert_eq!(
            repo.refs().resolve("refs/heads/main").unwrap(),
            resolved_oid
        );
        assert_eq!(api(&mut repo, &ctx, Some(valid)).0, 409);
        assert_eq!(
            repo.refs().resolve("refs/heads/main").unwrap(),
            resolved_oid
        );
    }
}
