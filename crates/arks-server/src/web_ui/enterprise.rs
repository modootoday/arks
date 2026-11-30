//! Enterprise collaboration surfaces for `arks serve` Web UI (Wave 4 — B5):
//! - Multi-Agent & Lease/Worktree Dashboard (`GET /agents`)
//! - Organization / Visibility (Public/Private) / Collaborators (`GET/POST /settings/access`)
//! - Notifications Mark-Read (`POST /notifications/mark-read`) & Watch/Unwatch (`POST /watch`)

use super::store::{
    ForgeStore, legacy_server_leases_dir, parse_form_urlencoded, server_leases_dir,
};
use super::{ActiveTab, RepoContext, html_escape, render_page};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::fs;

/// Render `GET /agents` showing active linked worktrees, lock/lease files, and active branches.
pub fn render_agents_dashboard(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let common = repo.common_dir();
    let mut worktrees = Vec::new();
    let wt_dir = common.join("worktrees");
    if let Ok(rd) = fs::read_dir(&wt_dir) {
        for ent in rd.flatten() {
            if ent.path().is_dir() {
                let name = ent.file_name().to_string_lossy().into_owned();
                let head = fs::read_to_string(ent.path().join("HEAD"))
                    .unwrap_or_else(|_| "detached".into())
                    .trim()
                    .to_string();
                let locked = ent.path().join("locked").is_file();
                worktrees.push((name, head, locked));
            }
        }
    }
    worktrees.sort_by(|a, b| a.0.cmp(&b.0));

    let mut locks = Vec::new();
    for candidate in ["index.lock", "HEAD.lock", "packed-refs.lock"] {
        if common.join(candidate).exists() {
            locks.push(candidate.to_string());
        }
    }
    let mut seen_leases = BTreeSet::new();
    for lease_dir in [server_leases_dir(common), legacy_server_leases_dir(common)] {
        if let Ok(rd) = fs::read_dir(&lease_dir) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                if seen_leases.insert(name.clone()) {
                    locks.push(format!("lease:{name}"));
                }
            }
        }
    }

    let mut wt_rows = String::new();
    for (name, head, locked) in &worktrees {
        let badge = if *locked {
            "<span class=\"badge u-text-red\">locked</span>"
        } else {
            "<span class=\"badge badge-green\">active</span>"
        };
        wt_rows.push_str(&format!(
            "<tr><td><strong>{}</strong></td><td class=\"mono\">{}</td><td>{badge}</td></tr>",
            html_escape(name),
            html_escape(head),
        ));
    }
    if wt_rows.is_empty() {
        wt_rows.push_str(
            "<tr><td colspan=\"3\" class=\"muted\">No linked agent worktrees active. Create one with <code>arks worktree add ../agent-1 -b agent/task</code>.</td></tr>",
        );
    }

    let lock_html = if locks.is_empty() {
        "<span class=\"badge badge-green\">0 active locks / leases (clean)</span>".to_string()
    } else {
        locks
            .iter()
            .map(|l| {
                if let Some(lease_name) = l.strip_prefix("lease:") {
                    format!(
                        "<form method=\"post\" action=\"{m}/agents/leases/unlock\" class=\"reaction-chip\">\
                         {csrf}\
                         <input type=\"hidden\" name=\"lease\" value=\"{}\" />\
                         <span class=\"badge\">{}</span>\
                         <button class=\"btn\" type=\"submit\">Force Unlock</button></form>",
                        html_escape(lease_name),
                        html_escape(l),
                    )
                } else {
                    format!("<span class=\"badge\">{}</span> ", html_escape(l))
                }
            })
            .collect::<String>()
    };

    let body = format!(
        "<div class=\"toolbar\"><strong>Multi-Agent Sessions &amp; Leases</strong>\
         <span class=\"muted\">{} branches · {} linked worktrees</span></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Lock &amp; Lease Contention Monitor</strong></div>\
         <div class=\"card-body\">{lock_html}</div></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Active Agent Worktrees</strong></div>\
         <table class=\"tree-table\">{wt_rows}</table></div>",
        ctx.branches.len(),
        worktrees.len(),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Insights,
        &format!("Agents & Leases — {}", ctx.name),
        &body,
    )
}

/// Render `GET /settings/access` for Organization namespace, Public/Private visibility, and Collaborators.
pub fn render_access_settings(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let vis = if store.visibility == "private" {
        "private"
    } else {
        "public"
    };
    let org = store.org_name.as_deref().unwrap_or("");
    let collab_rows = if store.collaborators.is_empty() {
        "<tr><td class=\"muted\">No explicit collaborators added yet.</td></tr>".to_string()
    } else {
        store
            .collaborators
            .iter()
            .map(|c| {
                format!(
                    "<tr><td><strong>@{}</strong></td>\
                     <td class=\"u-right\"><form method=\"post\" action=\"{m}/settings/access\">\
                     {csrf}\
                     <input type=\"hidden\" name=\"remove_collaborator\" value=\"{}\" />\
                     <button class=\"btn\" type=\"submit\">Remove</button></form></td></tr>",
                    html_escape(c),
                    html_escape(c),
                )
            })
            .collect::<String>()
    };
    let pub_sel = if vis == "public" { " selected" } else { "" };
    let priv_sel = if vis == "private" { " selected" } else { "" };

    let body = format!(
        "<div class=\"toolbar\"><a href=\"{m}/settings\">← Settings</a> <strong>Organization, Visibility &amp; Access</strong>\
         <span class=\"badge\">{}</span></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Repository Visibility &amp; Organization</strong></div>\
         <form class=\"card-body u-flex u-gap-25 u-wrap u-items-center\" method=\"post\" action=\"{m}/settings/access\">\
           {csrf}\
           <label>Organization: <input class=\"input\" type=\"text\" name=\"org_name\" value=\"{}\" placeholder=\"e.g. acme-eng\" /></label>\
           <label>Visibility: <select class=\"input\" name=\"visibility\">\
             <option value=\"public\"{pub_sel}>Public</option>\
             <option value=\"private\"{priv_sel}>Private (requires auth for clone &amp; push)</option>\
           </select></label>\
           <button class=\"btn btn-primary\" type=\"submit\">Save Access Settings</button>\
         </form></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Collaborators</strong></div>\
         <table class=\"tree-table\">{collab_rows}</table>\
         <form class=\"card-body u-flex u-gap-2\" method=\"post\" action=\"{m}/settings/access\">\
           {csrf}\
           <input class=\"input\" type=\"text\" name=\"add_collaborator\" placeholder=\"Username to add...\" required />\
           <button class=\"btn\" type=\"submit\">Add Collaborator</button>\
         </form></div>",
        vis,
        html_escape(org),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Access & Visibility — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /settings/access`.
pub fn handle_access_settings(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if let Some(vis) = form.get("visibility") {
        store.visibility = if vis.trim() == "private" {
            "private".into()
        } else {
            "public".into()
        };
    }
    if let Some(org) = form.get("org_name") {
        let trimmed = org.trim();
        store.org_name = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(add) = form.get("add_collaborator") {
        let u = add.trim();
        if !u.is_empty() && !store.collaborators.iter().any(|c| c == u) {
            store.collaborators.push(u.to_string());
        }
    }
    if let Some(rem) = form.get("remove_collaborator") {
        let u = rem.trim();
        store.collaborators.retain(|c| c != u);
    }
    let _ = store.commit();
    ctx.redirect("/settings/access")
}

/// Handle `POST /notifications/mark-read` marking a notification key (or `"all"`) as read.
pub fn handle_mark_notifications_read(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let key = form
        .get("key")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("all");
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if !store.read_notifications.iter().any(|k| k == key) {
        store.read_notifications.push(key.to_string());
        let _ = store.commit();
    }
    ctx.redirect("/notifications")
}

/// Handle `POST /watch` toggling Watch/Unwatch for the current user.
pub fn handle_toggle_watch(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let actor = super::auth_api::resolve_actor(&store, req)
        .map(|(u, _)| u)
        .or_else(|| {
            form.get("user")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "operator".into());
    if let Some(pos) = store.watchers.iter().position(|w| w == &actor) {
        store.watchers.remove(pos);
    } else {
        store.watchers.push(actor);
    }
    let _ = store.commit();
    ctx.redirect("/notifications")
}
